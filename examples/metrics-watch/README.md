# Metrics watch: your own calculation and an explanation from a model

`metrics-watch.grus` asks for the figures of the day, compares them with your own command and tells the operator what is out of the ordinary:

```
Program metrics-watch
Goal: notice unusual changes in the store early

Fetch https://metrics.example.com/daily, into data
Run compare on {data}, into changes
Explain in five lines what is unusual in {changes}, into report
Tell the operator {report}
Return report
```

`compare` is not a tool of the model. It is a command that the operator defines in `daemon.toml`. The kernel runs it in a box without network, keys or folders, gives it `{data}` on standard input and deletes the box at the end. The model only receives the lines that changed.

## The command

`image/compare` takes a table with one row per day and compares the last one with the average of the days before:

```sh
examples/metrics-watch/image/compare --days 7 < examples/metrics-watch/daily.csv
```

## Try it without a model or Podman

```sh
grusmi test examples/metrics-watch
```

## Run it

1. Build the image and add the command to your configuration with its id:

   ```sh
   image="$(podman build --quiet examples/metrics-watch/image)"
   sed "s/<image>/$image/" examples/metrics-watch/commands.toml >> ~/.config/grusmi/daemon.toml
   ```

2. Restart the daemon and check that the box starts:

   ```sh
   grusmi daemon stop
   grusmi daemon start
   grusmi doctor
   ```

3. Change the URL of the program to that of your figures. You need a model node and an HTTP node that allows that site.

4. Run the program. The first time it shows what `run.compare` runs, in which image and with which limits, and asks:

   ```sh
   grusmi run examples/metrics-watch/metrics-watch.grus
   ```

If you later change the image, the arguments or the limits of `compare`, the program does not run until you approve the change in `grusmi inbox`.

`confidential = false` says that what `compare` computes may reach a model that only takes public data. Remove it if your figures are not public.
