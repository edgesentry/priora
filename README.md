# priora

**priora** is a local command-line tool (the binary name is provisional) for turning public robotics metadata into a bundle you can query without standing up a graph server. It answers a practical question: given what was collected from public sources, what is linked, what source URL asserts each link, and what stayed unresolved?

## How it works

Collect steps write a **bundle directory** of Parquet tables (`nodes.parquet`, `edges.parquet`, `conflicts.parquet`) plus a manifest. A committed **ontology** defines allowed node kinds, edge kinds, and properties. You write **Intent JSON** against that schema; the CLI compiles it to parameter-bound Cypher with Ontographia, runs it in-process on Relate over the bundle, and prints **JSON rows**. Each row uses the Intent return `as_name` keys (for a traversed edge, `source` holds `asserting_source`); ids and URLs are only those present in the bundle.

```mermaid
flowchart LR
  sources[Public metadata] --> collect[priora collect-search]
  collect --> bundle[Parquet bundle]
  bundle --> schema[priora schema]
  schema --> intent[Intent JSON]
  intent --> query[priora query]
  query --> rows[JSON rows]
  bundle --> preflight[priora preflight]
```

## Install

When the Homebrew tap is available:

```bash
brew install edgesentry/tap/priora
```

From a release tag in this repository:

```bash
cargo install --git https://github.com/edgesentry/priora --tag v0.1.0 --locked
```

## Quick start

Replace paths with directories on your machine. `collect-search live` uses the network; the other steps are local once the bundle exists.

```bash
priora collect-search live ./my-bundle so101-search
priora schema
priora query ./my-bundle ./intent.json
priora preflight ./my-bundle ./overlay.json
```

Write `intent.json` from the `priora schema` output. See `priora query --help` for a minimal Intent example.

## Uninstall

```bash
brew uninstall priora
```

```bash
cargo uninstall priora
```

Delete bundle directories you created (for example `./my-bundle` above).

## Known limits

There is no persisted on-disk graph yet: each `query` (and related commands) load Parquet into memory for that run only.

Full command usage, options, and additional workflows (compare, bundle, committed `ask` intents, and others) are in `priora --help`.