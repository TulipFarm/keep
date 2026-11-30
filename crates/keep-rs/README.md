# keep-rs

Rust HTTP client SDK for [Keep](https://github.com/TulipFarm/keep) Memory and Knowledge.

## Install

```sh
cargo add keep-rs
```

## Quickstart

```rust
use keep_rs::{
    KeepClient, KeepConfig, KnowledgeIngestRequest, KnowledgeSearchRequest,
    MemoryReadRequest, MemoryWriteRequest, Scope,
};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let client = KeepClient::new(
        KeepConfig::new("http://127.0.0.1:7357")?.token("your-token"),
    )?;
    // Or read KEEP_ENDPOINT and KEEP_TOKEN / KEEP_TOKEN_FILE from the environment:
    // let client = KeepClient::from_env()?.expect("KEEP_ENDPOINT not set");

    let scoped = client.scope(Scope::project("alex", "billing-api"));

    scoped
        .memory()
        .write(MemoryWriteRequest::text("/topics/notes.md", "# Notes\n"))
        .await?;

    let file = scoped
        .memory()
        .read(MemoryReadRequest::path("/topics/notes.md"))
        .await?;
    println!("{}", file.text);

    scoped
        .knowledge()
        .ingest(
            KnowledgeIngestRequest::document("Keep stores cited facts and passages.")
                .source_id("doc-1")
                .collection("docs")
                .replace(true),
        )
        .await?;

    let results = scoped
        .knowledge()
        .search(KnowledgeSearchRequest::new("cited facts").limit(5))
        .await?;
    println!("{} hit(s)", results.hits.len());

    Ok(())
}
```
