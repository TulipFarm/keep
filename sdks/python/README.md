# Keep Python SDK (`keep-sdk`)

Typed sync and async Python HTTP client for `keep serve`.

## Usage

```python
from keep_sdk import KeepClient

keep = KeepClient(endpoint="http://127.0.0.1:7357", token="...")
scoped = keep.for_scope({"user": "alex", "project": "demo"})

scoped.memory.write(path="/you/profile.md", text="# Alex\n\nPrefers concise answers.\n")
scoped.knowledge.ingest(source_id="notes-1", text="Alex works on Keep in Lisbon.")
results = scoped.knowledge.search(query="Where does Alex work?", budget_tokens=2000)
```

Async usage (`httpx` required):

```python
from keep_sdk import AsyncKeepClient

async with AsyncKeepClient(endpoint="http://127.0.0.1:7357", token="...") as keep:
    res = await keep.knowledge.search(query="Where does Alex work?")
```

## Tests

```sh
PYTHONPATH=src python3 -m unittest discover -s tests
```
