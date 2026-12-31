# Customers: a program in parts

The folder is the program. `customers.grus` is the main file and has the name of the folder. The other files are parts, and each one teaches a phrase:

| File | Phrase | Who wrote it |
|---|---|---|
| `classify.grus` | `Classify {message}` | You |
| `file-complaint.grus` | `File the complaint {message} from {file}` | You |
| `ana/polite-reply.grus` | `Write a polite reply to {message}` | Ana: it is in the folder `ana/` |

```
Program customers
Goal: Help a small shop answer its customers
Input file: a file name
Allow ana/polite-reply to sys_tell

Read inbox/{file}, into message
Classify {message}, using ./classify, into kind
Write a polite reply to {message}, using ana/polite-reply, into answer
Save {answer} to replies/{file}
If kind is complaint:
  File the complaint {message} from {file}, using ./file-complaint
Return answer
```

A part is named by its path, which always has a slash: `./classify` is in this folder and `ana/polite-reply` is by Ana.

## What someone else wrote

`ana/polite-reply` tells the operator when it removes a promise. A part by someone else is blocked by default, so the program only compiles if it allows that, with `Allow ana/polite-reply to sys_tell`. Try removing the line: the error gives you the one that is missing, ready to copy.

When you approve the program, the lines written by others are shown in full under `written by others`.

## Try it without a model

```sh
grusmi test examples/customers
```

Each part has its own cases next to it: those of `classify.grus` are in `classify.test.toml`.

## Run it

You need a daemon with a model node and a files node: see [Your first program](https://grusmi.com/first-program/). Copy the message into `root`, the folder of your files node, and run the program by its folder:

```sh
mkdir -p <root>/inbox
cp examples/customers/files/inbox/ana.txt <root>/inbox/
grusmi run examples/customers --input file=ana.txt
```
