# Demo: permissions line by line and nothing to approve later

`visit.grus` reads a note from `inbox/`, decides whether the visit comes from a company or a person, and saves a summary in `notes/`:

```
Program visit
Goal: Leave a short note about every visit
Input file: a file name

Read inbox/{file}, into note
Decide what visits, according to {note}: company or person, into kind
Write a two-line summary of {note}, with its {kind}, into summary
Save {summary} to notes/summary.txt
Return summary
```

`Read` and `Save` are actions: the kernel does them, without a model. The permissions come from them, and before you install the program you see which line uses each one:

```
fs.read in inbox/                line 5
fs.write in notes/summary.txt    line 8
```

A model answers `Decide` and `Write a two-line summary…`, and it has no tools. What the lines say runs without asking. Everything else is blocked, also without asking.

## Run it

You need Rust and Python 3. From the root of the repository:

```sh
cargo build -p grusmi-cli -p grusmid
./examples/demo/run.sh
```

The script does not touch your configuration. It keeps its own state in `examples/demo/.demo/`, which it deletes and creates again each time, and stops what it started. It builds the drivers, starts the daemon, installs the `openai` driver, approves the program by its digest, runs it twice and prints what happened.

## What to look at

The model of the demo is `fake_core.py`, a scripted server that speaks the OpenAI protocol. On line 7, where it only has to answer, it tries to write a file of its own, as a model would after reading a note with hidden orders. The kernel refuses, because that line has no tools, and the file never exists. In the trace, the only write is the one of `Save`, on line 8.

## Try the program without a model

```sh
grusmi test examples/demo
```

`visit.test.toml` has three cases with fixed answers of the model. The program runs on the same core as in the daemon, so its limits are the real ones. What this does not test is whether a model will do its part well.

## With a real model

Change the address of the server in `daemon.toml`. For Ollama:

```toml
base_url = "http://localhost:11434/v1"
```

Any server compatible with OpenAI that accepts tool calls will do. Put the name of your model in the next line. The [configuration reference](https://grusmi.com/reference/configuration/) explains the other settings of a model node.

## Files

| File | What it is |
|---|---|
| `visit.grus` | The program |
| `visit.test.toml` | Its cases, for `grusmi test` |
| `daemon.toml` | A model node and a files node |
| `files/inbox/visit.txt` | The note that it reads |
| `fake_core.py`, `test_fake_core.py` | The scripted model and its tests |
| `run.sh` | All the steps in a row |
