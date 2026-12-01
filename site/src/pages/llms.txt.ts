import { repo, docs } from "../data/site";

export const GET = () =>
  new Response(
    `# Keep

> Keep is open-source, security-conscious memory and knowledge for AI agents, written in Rust. Built on systems, provenance, and evaluation fundamentals — not a prompt wrapper over a vector database. It separates curated, versioned Markdown Memory from append-only bi-temporal Knowledge with exact citations, prompt-injection framing, permission-safe retrieval, and backup-replayable forgetting. Apache-2.0. Research preview.

Status: Keep is a research preview. No benchmark results are published yet.

- [Homepage in Markdown](https://keep.tulipfarm.ai/index.md): what Keep does, where it runs, status, FAQ
- [Install instructions for agents](https://keep.tulipfarm.ai/install.md): plain-English agentic setup (local or remote, harness detection, memory import, background service)
- [Uninstall instructions for agents](https://keep.tulipfarm.ai/uninstall.md): plain-English agentic uninstall (optional Markdown backup, app disconnect, safe by default)
- [Install script](https://keep.tulipfarm.ai/install.sh) and [Uninstall script](https://keep.tulipfarm.ai/uninstall.sh)
- [Memory](${docs.memory})
- [Knowledge](${docs.knowledge})
- [Server and agent setup](${docs.server})
- [Benchmark methodology](${docs.method})
- [Source code](${repo})
`,
    { headers: { "Content-Type": "text/plain; charset=utf-8" } },
  );
