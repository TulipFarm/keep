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

  it("accepts URL endpoints and refuses redirects", async () => {
    const calls: Array<{ url: string; redirect?: RequestRedirect }> = [];
    const mockFetch: typeof globalThis.fetch = async (input, init) => {
      calls.push({ url: String(input), redirect: init?.redirect });
      return new Response(JSON.stringify({ status: "ready", version: "0.1.0" }), {
        status: 200,
        headers: { "content-type": "application/json" },
      });
    };

    const client = new KeepClient({
      endpoint: new URL("http://127.0.0.1:7357"),
      fetch: mockFetch,
    });
    const info = await client.ready();
    assert.equal(info.status, "ready");
    assert.equal(info.version, "0.1.0");
    assert.equal(calls[0].url, "http://127.0.0.1:7357/v1/health/ready");
    assert.equal(calls[0].redirect, "error");
  });

  it("omits bearer token on health routes but sends it on tools and POST routes", async () => {
    const authByPath: Record<string, string | null> = {};
    const mockFetch: typeof globalThis.fetch = async (input, init) => {
      const url = new URL(String(input));
      const headers = new Headers(init?.headers);
      authByPath[url.pathname] = headers.get("authorization");
      if (url.pathname === "/v1/tools") {
        return new Response(JSON.stringify({ tools: [] }), {
          status: 200,
          headers: { "content-type": "application/json" },
        });
      }
      return new Response(JSON.stringify({ status: "ready", version: "0.1.0" }), {
        status: 200,
        headers: { "content-type": "application/json" },
      });
    };

    const client = new KeepClient({
      endpoint: "http://127.0.0.1:7357",
      token: "secret-tok",
      fetch: mockFetch,
    });

    await client.health();
    await client.live();
    await client.ready();
    await client.tools();

    assert.equal(authByPath["/v1/health"], null);
    assert.equal(authByPath["/v1/health/live"], null);
    assert.equal(authByPath["/v1/health/ready"], null);
    assert.equal(authByPath["/v1/tools"], "Bearer secret-tok");
  });

  it("maps timeouts, unreachable hosts, and 503 non-JSON responses to KeepError.unavailable", async () => {
    const slow = new KeepClient({
      endpoint: "http://127.0.0.1:7357",
      timeoutMs: 10,
      fetch: (_input, init) =>
        new Promise((_resolve, reject) =>
          init?.signal?.addEventListener("abort", () => reject(init.signal?.reason)),
        ),
    });
    await assert.rejects(
      () => slow.ready(),
      (err: unknown) => {
        assert.ok(err instanceof KeepError);
        assert.equal(err.unavailableReason, "timeout");
        assert.equal(err.isRetryable, true);
        return true;
      },
    );

    const unreachable = new KeepClient({
      endpoint: "http://127.0.0.1:7357",
      fetch: async () => {
        throw new TypeError("fetch failed");
      },
    });
    await assert.rejects(
      () => unreachable.ready(),
      (err: unknown) => {
        assert.ok(err instanceof KeepError);
        assert.equal(err.unavailableReason, "unreachable");
        return true;
      },
    );

    const notReady = new KeepClient({
      endpoint: "http://127.0.0.1:7357",
      fetch: async () => new Response("Service Unavailable", { status: 503 }),
    });
    await assert.rejects(
      () => notReady.ready(),
      (err: unknown) => {
        assert.ok(err instanceof KeepError);
        assert.equal(err.unavailableReason, "not_ready");
        assert.equal(err.status, 503);
        return true;
      },
    );
  });

  it("maps Keep wire errors to typed KeepError with conflictHead helper", async () => {
    const mockFetch: typeof globalThis.fetch = async () =>
      new Response(
        JSON.stringify({
          error: {
            code: "conflict",
            message: "revision mismatch",
            reason: "REVISION_MISMATCH",
            details: { current: { revisionId: "rev_2", version: "2" } },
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
        assert.equal(err.isConflict, true);
        assert.equal(err.isNotFound, false);
        assert.equal(err.isRetryable, false);
        assert.deepEqual(err.conflictHead(), { revisionId: "rev_2", version: "2" });
        return true;
      },
    );
  });
});
