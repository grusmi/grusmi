# Cake order: a local MCP server in a box

A bakery answers a customer with what is really left. An agent looks at the stock and sets aside what the order needs:

```
Program cake-order
Goal: answer a customer of the bakery with what is really left
Input order: what the customer asks for

Agent using stock to count and reserve, up to 10 actions, as one of reserved, missing, into state:
  Set aside what this order needs: {order}
  If something is missing, reserve nothing.
Write a short reply to {order}: its state is {state}, into reply
Return reply
```

The stock is an MCP server that runs on your machine, in a container without network. It sees one folder, the one that you give it, and no program reaches the tools that are not in `stock.toml`.

## Try it without a model, a container or the server

```sh
grusmi test examples/cake-order
```

## Run it

You need a model node, Podman and a daemon of your own. The [system service](https://grusmi.com/install/#as-a-system-service) cannot start containers.

1. Build the server and its image. The image has nothing else, so nothing is downloaded for it:

   ```sh
   cargo build --release --target x86_64-unknown-linux-musl -p stock-mcp
   image="$(podman build --quiet --file examples/cake-order/Containerfile target/x86_64-unknown-linux-musl/release)"
   ```

2. Install the bridge once. It serves every MCP server:

   ```sh
   contrib/package-drivers.sh ~/grusmi-drivers --release
   grusmi driver install ~/grusmi-drivers/mcp
   ```

3. Copy the folder with the stock, and write your image and your folder in the node:

   ```sh
   cp -r examples/cake-order/bakery ~/bakery
   sed "s/<image>/$image/; s#/home/you#$HOME#" examples/cake-order/stock.toml > stock.toml
   ```

4. Add the node and run the program:

   ```sh
   grusmi node add stock.toml
   grusmi run examples/cake-order/cake-order.grus --input order="a cake with cream and two sponges"
   ```

`~/bakery/stock.txt` now has less. The container started with the first action of the agent and ended with the job.

## Write your own

See what a server offers. This runs the image, so it asks you first:

```sh
grusmi node draft stock --mcp-box "sha256:$image" --run "stock-mcp /data" --folder ~/bakery:/data:change
```

Add `--tool count --tool reserve > stock.toml` to write the node. The draft suggests a class and a phrase, and the node is refused until you check both and remove each line `suggested`. Three things changed here: the phrases, the mode of `reserve`, which an agent needs, and the memory.

- Without `:change`, the server only reads the folder. This one could not set anything aside.
- The server also has `list` and `empty`. They are not in the node, so they do not exist for a program.

## Files

| File | What it is |
|---|---|
| `cake-order.grus` | The program |
| `cake-order.test.toml` | Its cases, for `grusmi test`, with the server simulated |
| `stock.toml` | The node, for `grusmi node add` |
| `src/` | The server: two small files that only need a JSON library |
| `Containerfile` | The image, with the server and nothing else |
| `bakery/` | The stock |
