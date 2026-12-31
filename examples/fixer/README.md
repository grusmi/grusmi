# Fixer: repair a project without touching it

`fixer.grus` receives a problem, lets an agent fix it in a copy of the project, and returns the difference only if the tests pass:

```
Program fixer
Goal: propose a small and safe fix
Input issue: what is failing

Copy src/, into work
Agent using work to change, tests to run, up to 30 actions and 10 minutes, into notes:
  Find the cause of {issue} and fix it in the copy.
  The tests are in work/tests/ and say what is expected: fix the program, not the tests.
  Run the tests before finishing.
Run tests on {work}, into check
If check passed is yes:
  Compare {work} with src/, into patch
  Return patch
Return notes
```

The folder `src/` never changes. If the tests do not pass, the program returns the notes of the agent.

## The project

`files/src/average` computes the average of a column of numbers and has a bug: it is only right with seven of them. `files/src/tests/run` says what is expected:

```sh
cd examples/fixer/files/src
sh tests/run
```

## The command

`commands.toml` defines `tests`, which runs those tests on the copy:

- `on = "copy"` mounts the copy in `/work`. What the command writes there is thrown away.
- `protected = ["tests/"]` mounts the tests of the original on top, read-only. If the agent changes those of the copy, it does not make them pass.

`protected` stops the tests from changing before they run, and nothing more. The code under test runs in the same box and could trick them, for example by answering only what they expect. Passing does not prove that the fix is good.

## Try it without a model or Podman

```sh
grusmi test examples/fixer
```

## Run it

1. Add the command to your configuration, with the id of an image that has `sh` and `awk`:

   ```sh
   podman pull docker.io/library/alpine:3.20
   image="$(podman image inspect --format '{{.Id}}' docker.io/library/alpine:3.20)"
   sed "s/<image>/$image/" examples/fixer/commands.toml >> ~/.config/grusmi/daemon.toml
   ```

2. Add a files node on `examples/fixer/files` and a model node.

3. Restart the daemon and check that the box starts:

   ```sh
   grusmi daemon stop
   grusmi daemon start
   grusmi doctor
   ```

4. Run the program. The first time it shows what the agent can change and what `run.tests` runs, and asks:

   ```sh
   grusmi run examples/fixer/fixer.grus --input "issue=the average of a single number is wrong" > fix.patch
   ```

5. Read the difference and apply it yourself:

   ```sh
   git -C examples/fixer/files/src apply < fix.patch
   ```

A model wrote that difference. Read it before you apply it.
