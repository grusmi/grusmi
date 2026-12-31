# Brief: a long document, part by part

`brief.grus` reads a report from `reports/`, takes out its decisions and saves them in `briefs/`:

```
Program brief
Goal: Brief long reports for the team
Input file: a file name

Read reports/{file}, into report
For each part of {report}, up to 4 at once, collecting found into decisions:
  List the decisions in {part}, with the code and the figure of each one, as a list of text, into found
Save {decisions} to briefs/{file}
Return decisions
```

The kernel does `Read`, `For each` and `Save`. The model only finds the decisions of each part, and it has no tools.

## Part by part

The kernel cuts the text into parts of up to 24,000 characters, at a title, an empty line, a line break or the end of a sentence. Together they are the original text: nothing is repeated or lost.

`up to 4 at once` reads several at a time, and `collecting found into decisions` joins the lists in the order of the report. No model joins them, so no decision is lost while copying. The saved file is a list in JSON.

If a part fails, the line fails and says which one. If the daemon restarts halfway, the parts that were done are not repeated.

## The report

`files/reports/minutes.txt` has about 81,000 characters, some 30 pages, with six decisions spread through it. A script writes it, always the same:

```sh
python3 examples/brief/make_report.py
```

## Try it without a model

```sh
grusmi test examples/brief
```

## Run it

You need a daemon with a model node and a files node: see [Your first program](https://grusmi.com/first-program/). Copy the report into `root`, the folder of your files node:

```sh
mkdir -p <root>/reports
cp examples/brief/files/reports/minutes.txt <root>/reports/
grusmi run examples/brief/brief.grus --input file=minutes.txt
```

## All or nothing

A line that names a value receives it whole: the kernel never trims it. If it does not fit in any model that the line may use, the line fails:

```
line 7, item 1 of 4: {part} does not fit in any core allowed here
```

`context_window`, in `[nodes.core]`, has to be the real window that your server runs with.
