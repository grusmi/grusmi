<p align="center"><img src="site/public/brand/symbol.svg" width="96" alt=""></p>

# Grusmi

The kernel for programs that reason: they use a model as a source of compute, the way others use the processor. It is a Linux daemon, written in Rust. You write what each program does in plain lines, and those lines are its only permissions: whatever they do not name is blocked.

```text
Program customers
Goal: Help a small shop answer its customers
Input file: a file name

Read inbox/{file}, into message
Decide what {message} is: order, question or complaint, into kind
Write a short and polite reply to {message}, into answer
Save {answer} to replies/{file}
If kind is complaint:
  Tell the operator {message}
Return answer
```

Before it runs you see what it can do and which line does it. You approve it once. If the model then tries to write another file, it cannot.

- **Permissions come from the text.** There is no separate file that can disagree with it.
- **Models are shared like processors.** Many programs can take turns with one model, or use several, local or in the cloud.
- **It goes on after a restart.** Every operation is written down before it happens.
- **Confidential data stays.** It leaves only with a line that says so.
- **Your agent can use it.** `grusmi mcp` offers it to any agent that speaks MCP.

## Status

It is an early project. It has been tested on one machine and nobody outside the project has audited it. It only runs on Linux, and formats can still change. The [status page](https://grusmi.com/status/) says what has been tested and what is known not to work.

## Try it

You need Linux on x86-64. [Download the latest release](https://github.com/grusmi/grusmi/releases/latest), or build it with Rust:

```sh
cargo build --release -p grusmi-cli -p grusmid -p grusmi-fake-model
contrib/package-drivers.sh ~/drivers --release
```

Then follow [Install](https://grusmi.com/install/) and [Your first program](https://grusmi.com/first-program/), which does not need a model.

## Documentation

- [What it is and is not](https://grusmi.com/what-it-is/)
- [The language](https://grusmi.com/reference/language/)
- [Security and its limits](https://grusmi.com/security/)
- [En español](https://grusmi.com/es/)

## Contributing

Ask in [Discussions](https://github.com/grusmi/grusmi/discussions) or write to hello@grusmi.com. To send a change, see [CONTRIBUTING.md](CONTRIBUTING.md). For a security problem, see [SECURITY.md](SECURITY.md) and do not open a public issue.

## License

[Apache-2.0](LICENSE).
