# Inspect: decide from a photo

`inspect.grus` looks at the photo of a returned box and decides what state it is in. If it is damaged, it saves a line about the damage in `claims/`:

```
Program inspect
Goal: Sort the photos of the boxes that come back
Input file: a file name

Read photos/{file}, as an image, into photo
Decide how the box in {photo} is: intact, damaged or unclear, into state
If state is damaged:
  Describe the damage of the box in {photo} in one line, into note
  Save {note} to claims/{file}.txt
Return state
```

`as an image` makes `Read` give the photo instead of its text. It also works with `Fetch`. Only the steps that think can look at it: `Decide`, a line for a model and the objective of an agent. An input cannot be an image; give the name of the file.

## The photos

`files/photos/` has two drawings of about 5 KB. A script writes them, always the same:

```sh
python3 examples/inspect/make_photos.py
```

PNG, JPEG and WebP up to 8 MiB are accepted. What counts is the content, not the extension. Another format, or a file that is empty or cut, makes the line fail before any model is called.

## Try it without a model

```sh
grusmi test examples/inspect
```

## Run it

You need a daemon with a model node and a files node: see [Your first program](https://grusmi.com/first-program/). The model has to see images, and the kernel does not guess it. You say it in its node:

```toml
[nodes.core]
images = true
```

Copy the photos into `root`, the folder of your files node:

```sh
mkdir -p <root>/photos
cp examples/inspect/files/photos/*.png <root>/photos/
grusmi run examples/inspect/inspect.grus --input file=damaged.png
```

Without a model that sees, the job does not start:

```
line 6 looks at an image and no core allowed here accepts images
```

A photo can have orders written on it. It is treated like any other file: it is not trusted, and it cannot choose a path or a destination.
