# Keep TypeScript SDK (`@tulipfarm/keep-sdk`)

Zero-dependency TypeScript HTTP client for `keep serve` using native `fetch`.

## Usage

```ts
import { KeepClient } from "@tulipfarm/keep-sdk";

const keep = new KeepClient({
  endpoint: "http://127.0.0.1:7357",
  token: process.env.KEEP_TOKEN,
});

const scoped = keep.forScope({ user: "alex", project: "demo" });

await scoped.memory.write({
  path: "/you/profile.md",
  text: "# Alex\n\nPrefers concise answers.\n",
});

await scoped.knowledge.ingest({
  source_id: "notes-1",
  title: "Project notes",
  text: "Alex works on Keep in Lisbon.",
});

const results = await scoped.knowledge.search({
  query: "Where does Alex work?",
  budget_tokens: 2000,
});
```

## Tests

```sh
node --test test/client.test.ts
```
