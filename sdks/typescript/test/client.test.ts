import assert from "node:assert/strict";
import { describe, it } from "node:test";
import { KeepClient, KeepError } from "../src/index.ts";

describe("KeepClient", () => {
  it("rejects endpoints with paths or query strings", () => {
    assert.throws(
      () => new KeepClient({ endpoint: "http://127.0.0.1:7357/v1" }),
      /origin/,
    );
    assert.throws(
      () => new KeepClient({ endpoint: "http://127.0.0.1:7357?a=1" }),
      /origin/,
    );
  });

  it("sends bearer token and default scope on scoped memory/knowledge calls", async () => {
    const calls: Array<{ url: string; method: string; auth?: string; body?: unknown }> = [];
    const mockFetch: typeof globalThis.fetch = async (input, init) => {
      const url = String(input);
      const headers = new Headers(init?.headers);
      calls.push({
        url,
        method: init?.method ?? "GET",
        auth: headers.get("authorization") ?? undefined,
        body: init?.body ? JSON.parse(String(init.body)) : undefined,
      });
      if (url.endsWith("/v1/memory/write")) {
        return new Response(
          JSON.stringify({
            scope: "alex/demo",
            path: "/you/profile.md",
            created: true,
            revisionId: "rev_1",
          }),
          { status: 200, headers: { "content-type": "application/json" } },
        );
      }
      return new Response(
        JSON.stringify({
          scope: "alex/demo",
          sourceId: "s1",
          partition: "project:demo",
          collection: "general",
          captured: true,
          replaced: false,
          report: { episodes_added: 1, episodes_unchanged: 0, replaced: false },
        }),
        { status: 200, headers: { "content-type": "application/json" } },
      );
    };

    const client = new KeepClient({
      endpoint: "http://127.0.0.1:7357",
      token: "secret-tok",
      fetch: mockFetch,
    }).forScope({ user: "alex", project: "demo" });

    const written = await client.memory.write({
      path: "/you/profile.md",
      text: "# Profile\n",
    });
    assert.equal(written.revisionId, "rev_1");

    const ingested = await client.knowledge.ingest({
      source_id: "s1",
      text: "Priya works at Northwind.",
    });
    assert.equal(ingested.captured, true);

    assert.equal(calls.length, 2);
    assert.equal(calls[0].auth, "Bearer secret-tok");
    assert.deepEqual((calls[0].body as { scope: unknown }).scope, {
      user: "alex",
      project: "demo",
    });
    assert.equal(calls[1].url, "http://127.0.0.1:7357/v1/knowledge/ingest");
  });

  it("maps Keep wire errors to typed KeepError", async () => {
    const mockFetch: typeof globalThis.fetch = async () =>
      new Response(
        JSON.stringify({
          error: {
            code: "conflict",
            message: "revision mismatch",
            reason: "REVISION_MISMATCH",
          },
        }),
        { status: 409, headers: { "content-type": "application/json" } },
      );

    const client = new KeepClient({
      endpoint: "http://127.0.0.1:7357",
      fetch: mockFetch,
    });

    await assert.rejects(
      () => client.memory.write({ path: "/a.md", text: "x", expected_revision_id: "old" }),
      (err: unknown) => {
        assert.ok(err instanceof KeepError);
        assert.equal(err.code, "conflict");
        assert.equal(err.status, 409);
        assert.equal(err.reason, "REVISION_MISMATCH");
        assert.equal(err.isRetryable, false);
        return true;
      },
    );
  });
});
