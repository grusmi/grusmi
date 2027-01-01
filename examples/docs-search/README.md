# Docs search: an MCP server as a node

`docs-search.grus` looks something up in the documentation of Microsoft and answers with what it found:

```
Program docs-search
Goal: answer a question with what the documentation says
Input question (public): what you want to know

Look up {question} in learn.microsoft.com, into pages
Write a short answer to {question} with only what {pages} says, into answer
Return answer
```

The first line is a tool of an MCP server. The daemon calls it; no model chooses it. Its phrase, its class and where it may go are written in `docs.toml`, and a person approves them.

## Try it without a model or network

```sh
grusmi test examples/docs-search
```

## Run it

You need a model node. The server is public and asks for no key.

1. Install the bridge once. It serves every MCP server:

   ```sh
   contrib/package-drivers.sh ~/grusmi-drivers --release
   grusmi driver install ~/grusmi-drivers/mcp
   ```

2. Look at what the server offers. This installs nothing and calls no tool:

   ```sh
   grusmi node draft docs --mcp https://learn.microsoft.com/api/mcp
   ```

3. Add the node and run the program:

   ```sh
   grusmi node add examples/docs-search/docs.toml
   grusmi run examples/docs-search/docs-search.grus --input question="how often can a timer start a function"
   ```

One search returned 46 KB in our test. Use a model with room for it.

## Write your own

`docs.toml` comes from a draft, corrected by hand:

```sh
grusmi node draft docs --mcp https://learn.microsoft.com/api/mcp --tool microsoft_docs_search > docs.toml
```

The draft suggests a class and a phrase. The node is refused until you check both and remove the line `suggested`. Three things changed here: the phrase, the name of the operation, and `confidential = "false"`, because this documentation is public.

## When the server changes

`fingerprint` ties the node to the tool that was approved. If the server changes its parameters or its annotations, the line fails and the tool is not called. See the change with:

```sh
grusmi node draft docs --compare
```

The server can change the tool after this example was written. Then `docs.toml` is out of date: make a new draft.

## Files

| File | What it is |
|---|---|
| `docs-search.grus` | The program |
| `docs-search.test.toml` | Its cases, for `grusmi test`, with the server simulated |
| `docs.toml` | The node, for `grusmi node add` |
