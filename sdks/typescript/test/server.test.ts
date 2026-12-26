import assert from "node:assert/strict";
import { it } from "node:test";
import { setTimeout as sleep } from "node:timers/promises";
import { KeepClient, KeepError, SEARCH_SOURCE_LIMIT } from "../src/index.ts";

const endpoint = process.env.KEEP_E2E_URL;
if (!endpoint) {
  throw new Error("KEEP_E2E_URL is not set. Run scripts/sdk-e2e.sh");
}

const root = new KeepClient({ endpoint });
const keep = root.forScope({ user: "ts-priya", project: "harbour" });

it("follows a bulk import to the end", async () => {
  const first = await keep.knowledge.ingestBatch({
    idempotency_key: "ts-import",
    documents: [
      { source_id: "ts-berths", title: "Berths", text: "Berth 4 is closed for dredging until May." },
      { source_id: "ts-radio", episodes: [{ speaker: "Tomas", text: "The pilot boat leaves at six." }] },
      { source_id: "ts-empty" },
    ],
  });
  assert.equal(first.closed, false);
  assert.deepEqual(first.documents.map((d) => d.state), ["stored", "stored", "failed"]);
  assert.equal(first.documents[2]?.error?.code, "invalid");

  const last = await keep.knowledge.ingestBatch({
    operation_id: first.operationId,
    documents: [],
    final: true,
  });
  assert.equal(last.closed, true);

  let operation = await keep.knowledge.operation({ operation_id: first.operationId });
  for (let i = 0; i < 150 && operation.state !== "complete"; i++) {
    await sleep(100);
    operation = await keep.knowledge.operation({ operation_id: first.operationId });
  }
  assert.equal(operation.state, "complete");
  assert.deepEqual(operation.counts, { total: 3, stored: 0, indexed: 2, unchanged: 0, failed: 1 });

  const page = await keep.knowledge.operation({
    operation_id: first.operationId,
    state: "indexed",
    limit: 1,
  });
  assert.equal(page.documents[0]?.sourceId, "ts-berths");
  assert.equal(typeof page.nextAfter, "number");

  await keep.knowledge.ingest({
    source_id: "ts-fuel",
    text: "Fuel deliveries arrive on Tuesdays.",
    priority: "bulk",
  });
});

it("builds context from a long source list, or says nothing is relevant", async () => {
  await keep.knowledge.ingest({
    source_id: "ts-gate",
    text: "The north gate is locked after nine at night.",
  });
  const source_ids = Array.from({ length: SEARCH_SOURCE_LIMIT - 1 }, (_, n) => `none-${n}`);
  source_ids.push("ts-gate");

  const found = await keep.knowledge.context({
    query: "When is the north gate locked?",
    budget_tokens: 500,
    source_ids,
    include: ["excerpts"],
  });
  assert.equal(found.status, "ok");
  assert.match(found.text, /locked after nine/);
  assert.equal(found.sources[0]?.source_id, "ts-gate");
  assert.equal(found.sections.excerpts?.state, "included");
  assert.equal(found.sections.facts?.state, "not_requested");

  const nothing = await keep.knowledge.context({ query: "north gate", source_ids: [] });
  assert.equal(nothing.status, "nothing_relevant");
  assert.deepEqual(nothing.sources, []);
});

it("adds, lists, changes and removes typed memory entries", async () => {
  const path = "/topics/rules.md";
  const added = await keep.memory.addEntry({
    path,
    text: "Never schedule a tug after ten at night.",
    kind: "rule",
    fields: { run: "r1" },
    sources: ["chat-1"],
  });
  assert.equal(added.created, true);
  assert.deepEqual(added.entry.fields, { run: "r1" });
  const entry_id = added.entry.entryId;

  const again = await keep.memory.addEntry({
    path,
    text: "Never schedule a tug after ten at night!",
    kind: "rule",
    sources: ["chat-2"],
  });
  assert.equal(again.merged, true);
  assert.equal(again.entry.entryId, entry_id);

  const updated = await keep.memory.updateEntry({
    path,
    entry_id,
    kind: "policy",
    expires_at: "2099-01-01",
  });
  assert.equal(updated.entry.kind, "policy");

  const listed = await keep.memory.listEntries({ path, kind: "policy" });
  assert.deepEqual(listed.entries.map((e) => e.entryId), [entry_id]);
  assert.match(listed.entries[0]?.expiresAt ?? "", /^2099-01-01/);

  const removed = await keep.memory.removeEntries({ path, entry_ids: [entry_id] });
  assert.deepEqual(removed.removed, [entry_id]);
});

it("deletes one scope and leaves the others", async () => {
  const gone = root.forScope({ user: "ts-omar", project: "old" });
  const kept = root.forScope({ user: "ts-omar", project: "new" });
  await gone.memory.write({ path: "/topics/a.md", text: "# A\n" });
  await kept.memory.write({ path: "/topics/a.md", text: "# A\n" });

  const scope = { user: "ts-omar", project: "old" };
  await assert.rejects(
    root.deleteScope({ scope, confirm: "old" }),
    (err: unknown) => err instanceof KeepError && err.code === "invalid",
  );
  const result = await root.deleteScope({ scope, confirm: "user:ts-omar/project:old" });
  assert.equal(result.memory.files, 1);
  assert.equal((await gone.memory.list()).files.length, 0);
  assert.equal((await kept.memory.list()).files.length, 1);

  const all = await root.deleteScope({
    scope: { user: "ts-omar" },
    all_projects: true,
    confirm: "user:ts-omar",
  });
  assert.equal(all.allProjects, true);
  assert.equal(all.memory.files, 1);
});
