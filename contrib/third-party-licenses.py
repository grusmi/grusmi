#!/usr/bin/env python3
import json
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TARGET = "x86_64-unknown-linux-musl"
SHIPPED = {"grusmi-cli", "grusmid", "grusmi-fake-model", "grusmi-launcher"}
SHIPPED |= {f"grusmi-driver-{name}" for name in ("openai", "gemini", "anthropic", "http", "mail", "mcp")}
NAMES = ("LICENSE", "LICENCE", "COPYING", "NOTICE", "UNLICENSE")
RULE = "=" * 78


def metadata():
    command = ["cargo", "metadata", "--format-version", "1", "--locked", "--filter-platform", TARGET]
    return json.loads(subprocess.run(command, cwd=ROOT, stdout=subprocess.PIPE, check=True).stdout)


def shipped_libraries(found):
    packages = {package["id"]: package for package in found["packages"]}
    needs = {
        node["id"]: [need["pkg"] for need in node["deps"] if any(kind["kind"] is None for kind in need["dep_kinds"])]
        for node in found["resolve"]["nodes"]
    }
    own = [package for package in packages.values() if package["source"] is None]
    pending = [package["id"] for package in own if package["name"] in SHIPPED]
    if len(pending) != len(SHIPPED):
        sys.exit("a package that the release ships is not in the workspace")
    seen = set()
    while pending:
        identifier = pending.pop()
        if identifier not in seen:
            seen.add(identifier)
            pending += needs[identifier]
    libraries = [packages[identifier] for identifier in seen if packages[identifier]["source"]]
    return sorted(libraries, key=lambda package: (package["name"], package["version"]))


def texts_of(package):
    folder = Path(package["manifest_path"]).parent
    files = sorted(path for path in folder.iterdir() if path.is_file() and path.name.upper().startswith(NAMES))
    return [path.read_text(encoding="utf-8", errors="replace").strip() for path in files]


def texts_by_library(libraries):
    texts = {package["id"]: texts_of(package) for package in libraries}
    for package in libraries:
        if texts[package["id"]]:
            continue
        siblings = [other for other in libraries if other["repository"] == package["repository"] and texts[other["id"]]]
        if not package["repository"] or not siblings:
            sys.exit(f"{package['name']} {package['version']} carries no license text")
        texts[package["id"]] = texts[siblings[0]["id"]]
    return texts


def main():
    libraries = shipped_libraries(metadata())
    texts = texts_by_library(libraries)
    owners = {}
    for package in libraries:
        for text in texts[package["id"]]:
            owners.setdefault(text, []).append(f"{package['name']} {package['version']}")
    print("The programs in this folder contain these libraries. Each one keeps its own license.\n")
    for package in libraries:
        print(f"- {package['name']} {package['version']}: {package['license']}")
    for text, names in owners.items():
        print(f"\n{RULE}\n{', '.join(names)}\n{RULE}\n\n{text}")


if __name__ == "__main__":
    main()
