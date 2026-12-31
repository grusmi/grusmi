# A driver for Grusmi

This is a starting point for a driver that lives in its own repository. It has one operation: it counts the words of a text.

## Make it yours

1. Copy this folder to a new repository. Its owner on GitHub must be the owner in the name of the driver: `ana/slack` is published from `github.com/ana/…`.
2. Change `your-name/words` in `package.toml`, `node.toml` and `src/lib.rs`. A test checks that they agree.
3. Write your operations in `src/lib.rs`. If you rename the binary, change it in `Cargo.toml`, `src/main.rs` and `build.sh`.
4. In `node.toml`, ask only for the network, secrets and paths that it needs. It is a suggestion: whoever installs the driver accepts each one. The `name` of the node starts the operations, so it has no hyphens. In `commit`, write the operations with that name, such as `words.erase`.
5. Run `cargo test` and commit the `Cargo.lock` that it writes.

## Try it on your machine

```sh
./build.sh
grusmi pack . --out dist
grusmi add ./dist
```

## Publish it

1. In the settings of the repository, turn on immutable releases, so that nobody can change a published version.
2. Put the same number in `version` of `package.toml` and in `VERSION` of `src/lib.rs`: 1, 2, 3.
3. Push a tag with that number, such as `v1`.

The action tests, builds and publishes the package. Its summary has the line that others will use:

```sh
grusmi add https://github.com/your-name/words/releases/download/v1/release.json
```

Building and publishing are separate jobs: the code of the driver never runs with permission to publish. Each file also has an attestation that says which commit and which action made it: `gh attestation verify <file> --repo your-name/words`.
