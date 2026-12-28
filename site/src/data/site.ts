export const repo = "https://github.com/TulipFarm/keep";
export const docs = {
  server: `${repo}/blob/main/docs/server.md`,
  memory: `${repo}/blob/main/docs/memory.md`,
  knowledge: `${repo}/blob/main/docs/knowledge.md`,
  method: `${repo}/blob/main/docs/benchmarks/methodology.md`,
  issues: `${repo}/issues`,
};

export const meta = {
  title: "Keep by TulipFarm: open-source memory for AI agents",
  description:
    "Keep is open-source, security-conscious memory and knowledge for AI agents, written in Rust. Built on systems, provenance, and evaluation fundamentals — not a prompt wrapper over a vector DB. MIT-licensed research preview.",
};

export const setupPrompt = "Read https://keep.tulipfarm.ai/install.md and install Keep for me.";

export const install = {
  heading: "Install in one step",
  lead: "Paste one sentence into an AI coding assistant, or run the install script. Works on macOS and Linux.",
  agent: { title: "Ask your agent", cmd: setupPrompt, note: "Paste into Claude Code, Codex, Copilot CLI, or OpenCode. It installs Keep and connects your apps." },
  script: { title: "Or run the script", cmd: "curl -fsSL https://keep.tulipfarm.ai/install.sh | sh", note: "Downloads one program and keeps memory in one file. No Docker or Rust on Apple silicon Macs and recent Linux." },
  links: [["Read install.md", "/install.md"], ["View install.sh", "/install.sh"], ["Read uninstall.md", "/uninstall.md"], ["View uninstall.sh", "/uninstall.sh"]] as [string, string][],
  copy: "Copy",
  copied: "Copied",
};

export const hero = {
  badge: "Open source · Local-first · Research preview",
  headline: "Memory your AI can't quietly rewrite.",
  sub: "One shared memory for all your AI assistants, built on systems, security, and evaluation fundamentals — not another prompt wrapper over a vector database.",
  hint: "Paste the prompt into Claude Code, Codex, or Copilot CLI to install Keep.",
  note: "Keep is a research preview. Built in Rust with honest benchmarks and no cherry-picked numbers.",
  primary: "Get Keep on GitHub",
  secondary: "Setup docs",
  copy: "Copy setup prompt",
  worksWith: ["Claude Code", "Claude Desktop", "Codex", "Copilot CLI", "OpenCode", "Cursor", "Local MCP apps"],
  storesIn: ["In memory", "Postgres + pgvector", "Postgres + Qdrant"],
  snippetLabel: "Install from source, then connect a local MCP agent",
  snippet: [
    "cargo install --path crates/keep-server --features local-embeddings",
    "keep --user me serve &",
    "keep --project my-app mcp --server http://127.0.0.1:7357",
  ],
};

export const flow = {
  caption: "Your AI tools share one local vault: versioned notes on top, timestamped facts below.",
  steps: [
    ["Work like you already do", "Write notes and chat with your AI as usual."],
    ["Keep saves every version", "Every edit becomes a new revision."],
    ["Keep extracts the facts", "Each fact keeps its dates and exact source."],
    ["Your AI starts informed", "Every new chat loads your notes and searches history."],
  ] as [string, string][],
};

export const does: [string, string][] = [
  ["Stop repeating yourself.", "Your rules and preferences load at the start of every chat."],
  ["No silent rewrites.", "Changed facts are marked replaced — never quietly erased."],
  ["Receipts for every answer.", "Every fact links back to the note or chat behind it."],
];

export const fandom = {
  heading: "See how Keep files a fandom",
  lead: "We gave Keep 142 pages of the Harry Potter Wiki. It read them into the people, places and things they name, the facts about each, and the page each fact came from. Click any dot.",
  hint: "Scroll to zoom · drag to move · click a dot",
};

export const where = {
  heading: "Runs where you want",
  lead: "On your laptop or your own server. No hosted service.",
  items: [
    ["In memory", "Zero setup. Memory clears on restart.", "keep --user me serve &"],
    ["With Postgres", "Survives restarts. Uses pgvector or Qdrant.", "docker compose --profile postgres-vector up -d"],
    ["Docker Compose", "Full stack using the prebuilt ghcr.io/tulipfarm/keep image.", "deploy/compose.yaml"],
  ] as [string, string, string][],
  link: ["Run with Docker Compose", `${repo}/blob/main/docs/server.md#run-with-docker-compose`] as [string, string],
};

export const demo = {
  heading: "Drag the date. See what was true.",
  lead: "Pick a topic and slide through time to see how Keep separates what's true today from what changed.",
  steps: ["Pick a topic", "Drag the date", "See what was true"],
  legend: ["True on this date", "Replaced later. Still stored.", "Not recorded yet"],
  label: "Example data",
  caption: "Sample data from an example workspace.",
  empty: "Nothing was recorded for this date. Pick a later date.",
};

export type Section = {
  id: string;
  n: number;
  eyebrow: string;
  title: string;
  lead: string;
  body: string;
  points: [string, string][];
  link?: [string, string];
};

export const sections: Section[] = [
  {
    id: "memory",
    n: 1,
    eyebrow: "Memory",
    title: "Curated notes, not vector soup",
    lead: "Deterministic, plain Markdown notes loaded at the start of every chat — separate from raw history.",
    body: "",
    points: [
      ["No silent overwrites.", "Compare-and-swap rejects stale edits; non-overlapping changes merge safely."],
      ["Lossless history & safe undo.", "Up to 100 revisions per file, saved byte for byte with stable entry IDs."],
      ["Prompt-injection hardened.", "Rendered as untrusted single-line JSON; exports block AGENTS.md and CLAUDE.md by default."],
      ["Real forgetting.", "Erases across revisions, trash, and receipts with a backup-replayable erasure journal."],
    ],
    link: ["How Memory works", docs.memory],
  },
  {
    id: "knowledge",
    n: 2,
    eyebrow: "Knowledge",
    title: "Bi-temporal facts with receipts",
    lead: "Append-only episodes and facts that track when something was true, when Keep learned it, and the exact source span.",
    body: "",
    points: [
      ["Two kinds of time.", "Query valid time (what was true then) or known time (what Keep knew then)."],
      ["Deterministic contradictions.", "Explicit active, superseded, and disputed states — never silent LLM deletes."],
      ["Permission-safe retrieval.", "Partition checks run before ranking, and source allowlists replay supersession."],
      ["Exact citations.", "Every fact links back to its source episode and character span."],
    ],
    link: ["How Knowledge works", docs.knowledge],
  },
  {
    id: "connect",
    n: 3,
    eyebrow: "Connect",
    title: "One local hub, built for real ops",
    lead: "Share one memory across Claude, Codex, Copilot, and Cursor with production-minded controls.",
    body: "",
    points: [
      ["Local MCP + HTTP.", "Works with any local MCP client, HTTP scripts, and the keep-rs Rust SDK."],
      ["Scoped auth & TLS.", "Constant-time scoped tokens, private to 127.0.0.1 by default, TLS for remote DBs."],
      ["Bounded local embeddings.", "Configurable ONNX CPU/thread caps and content-addressed vector reuse."],
    ],
    link: ["Setup for each agent", docs.server],
  },
  {
    id: "status",
    n: 4,
    eyebrow: "Status",
    title: "Scientifically honest status",
    lead: "Evaluation fundamentals first — no cherry-picked benchmark numbers before beating simpler baselines.",
    body: "",
    points: [
      ["Preregistered manifests.", "SHA-256-pinned runs, sealed holdouts, and equal-budget baselines (bm25-6k, dense-6k)."],
      ["Calibrated & explicit.", "Length-only fit masks, calibrated judges, and failed answers never dropped from denominators."],
      ["No claims yet.", "Works today, but our runs haven't passed our own gate yet."],
    ],
    link: ["Read the methodology", docs.method],
  },
  {
    id: "open-source",
    n: 5,
    eyebrow: "Open source",
    title: "Open source, MIT",
    lead: "Written in Rust with #![forbid(unsafe_code)]. One public repo for server, memory, knowledge, and benchmarks.",
    body: "",
    points: [
      ["Conformance-tested.", "Shared storage suites run across in-memory, Postgres + pgvector, and Postgres + Qdrant."],
      ["Audit everything.", "Datasets keep their own licences; you download and verify them yourself."],
    ],
    link: ["View the repository", repo],
  },
];

export const faq: [string, string][] = [
  [
    "What is Keep?",
    "Keep is a shared memory for your AI assistants. It stores short notes your AI reads in every chat, plus a record of facts with their sources and dates, so you can see what changed and when. It is open source, written in Rust, connects to AI apps over MCP, and is a research preview.",
  ],
  [
    "Do I need to be a developer to use Keep?",
    "Not to use it, but setup happens on the command line today. The easiest way is to paste the setup prompt into an AI coding assistant such as Claude Code and let it install Keep for you. After that, your connected AI apps use Keep on their own.",
  ],
  [
    "What is MCP?",
    "MCP (Model Context Protocol) is an open standard that lets AI apps such as Claude, Codex and Cursor connect to tools and data. Keep is one of those tools, so any MCP app that can run a local server on your computer can use it.",
  ],
  [
    "How is Keep different from RAG or a vector database?",
    "Most memory tools flatten everything into one vector store and overwrite facts in place. Keep separates curated, versioned Markdown standing state (Memory) from append-only episodic history (Knowledge). Facts are bi-temporal (valid time and known time), resolve contradictions deterministically into active, superseded, or disputed states, and carry exact character-span citations back to their source.",
  ],
  [
    "How does Keep handle prompt injection and security?",
    "Memory context is wrapped as untrusted data in labelled single-line JSON blocks so stored notes cannot pose as prompt instructions, and exports refuse instruction filenames like AGENTS.md and CLAUDE.md by default. Retrieval and the book index enforce partition permissions before ranking, tokens are verified in constant time, and remote Postgres or Qdrant connections require TLS by default.",
  ],
  [
    "Which agents and models does Keep work with?",
    "Claude Code, Claude Desktop, Codex, Copilot CLI, OpenCode, Cursor, and any MCP client that can start a stdio server. The agentic installer detects your apps, connects the ones you want, and offers to import existing memories. Keep sets no chat model for you. Your agent keeps its own.",
  ],
  [
    "Can I run Keep myself?",
    "Yes. Paste the install.md prompt into your coding agent, or run install.sh yourself. Both set up Keep locally or connect to a remote server, pick a free port automatically, and install a background service (launchd / systemd). On an Apple silicon Mac or a recent Linux you need neither Docker nor Rust. Remove it anytime with uninstall.md or uninstall.sh.",
  ],
  ["Is Keep open source?", "Yes. Keep is MIT-licensed and the code is public on GitHub."],
  [
    "How much does Keep cost?",
    "Keep is open source and you run it yourself. The repo states no hosted service and no price.",
  ],
  [
    "Is Keep ready for production?",
    "No. Keep is a research preview and the server is an alpha. The benchmark that decides whether Keep is worth using is not finished. Use it where losing a note is acceptable.",
  ],
  [
    "Does Keep send my data to a model provider?",
    "Not by default. Out of the box, Keep extracts facts with local rules and embeds Knowledge with a local model downloaded once on first start, so nothing leaves your machine. You can optionally configure an OpenAI-compatible model endpoint for model-backed extraction and summaries.",
  ],
  [
    "Does Keep ever delete anything?",
    "Only when you ask. Edits, undos and changed facts become new revisions or fact versions. Old revisions are kept for up to 30 days, and forgetting erases one or many sources for good and returns a signed receipt for each.",
  ],
];

export const inside = {
  heading: "What's inside",
  lead: "Systems, security, and evaluation fundamentals first — two distinct memory primitives, one local Rust server, and an honest status.",
};

export const footer = "Keep is open source under MIT and is a research preview from TulipFarm.";

export const facts = [
  { old: "Pro plan is $29/mo", oldWhen: "2026-01-20 → 2026-06-03", now: "Pro plan is $39/mo", nowWhen: "2026-06-03 → now" },
  { old: "Notes live in Notion", oldWhen: "2026-03-02 → 2026-09-14", now: "Notes in Google Docs", nowWhen: "2026-09-14 → now" },
  { old: "Uses Node 22", oldWhen: "2026-02-11 → 2026-10-08", now: "Uses Node 26", nowWhen: "2026-10-08 → now" },
];

export type Line = ["", string] | ["add", string] | ["del", string];
export const revisions: Line[][] = [
  [["", "# project-notes"], ["", "- Write replies in short, plain English"], ["", "- Pro plan is $29/mo"], ["", "- Uses Node 22"]],
  [["", "# project-notes"], ["", "- Write replies in short, plain English"], ["", "- Pro plan is $29/mo"], ["del", "- Uses Node 22"], ["add", "- Uses Node 26"]],
  [["", "# project-notes"], ["", "- Write replies in short, plain English"], ["del", "- Pro plan is $29/mo"], ["add", "- Pro plan is $39/mo"], ["", "- Uses Node 26"], ["add", "- Never share customer emails"]],
];
