import json
import unittest

from keep_sdk import ErrorCode, KeepClient, KeepError


class KeepClientTests(unittest.TestCase):
    def test_rejects_non_origin_endpoints(self) -> None:
        with self.assertRaises(ValueError):
            KeepClient("http://127.0.0.1:7357/v1")
        with self.assertRaises(ValueError):
            KeepClient("http://127.0.0.1:7357?foo=1")

    def test_scoped_memory_and_knowledge_calls_include_token_and_scope(self) -> None:
        calls: list[dict[str, object]] = []

        def transport(method: str, url: str, headers: dict[str, str], body: bytes | None, _timeout: float) -> tuple[int, str]:
            calls.append(
                {
                    "method": method,
                    "url": url,
                    "auth": headers.get("authorization"),
                    "body": json.loads(body.decode("utf-8")) if body else None,
                }
            )
            if url.endswith("/v1/memory/write"):
                return 200, json.dumps({"scope": "alex/demo", "path": "/you/profile.md", "revisionId": "rev_1"})
            return 200, json.dumps({"scope": "alex/demo", "sourceId": "s1", "captured": True})

        client = KeepClient(
            "http://127.0.0.1:7357",
            token="secret-tok",
            transport=transport,
        ).for_scope({"user": "alex", "project": "demo"})

        written = client.memory.write(path="/you/profile.md", text="# Profile\n")
        self.assertEqual(written["revisionId"], "rev_1")

        ingested = client.knowledge.ingest(source_id="s1", text="Priya works at Northwind.")
        self.assertTrue(ingested["captured"])

        self.assertEqual(len(calls), 2)
        self.assertEqual(calls[0]["auth"], "Bearer secret-tok")
        self.assertEqual(calls[0]["body"]["scope"], {"user": "alex", "project": "demo"})
        self.assertEqual(calls[1]["url"], "http://127.0.0.1:7357/v1/knowledge/ingest")

    def test_maps_wire_errors_to_typed_keep_error(self) -> None:
        def transport(_method: str, _url: str, _headers: dict[str, str], _body: bytes | None, _timeout: float) -> tuple[int, str]:
            return 409, json.dumps(
                {
                    "error": {
                        "code": "conflict",
                        "message": "revision mismatch",
                        "reason": "REVISION_MISMATCH",
                    }
                }
            )

        client = KeepClient("http://127.0.0.1:7357", transport=transport)
        with self.assertRaises(KeepError) as ctx:
            client.memory.write(path="/a.md", text="x", expected_revision_id="old")
        self.assertEqual(ctx.exception.code, ErrorCode.CONFLICT)
        self.assertEqual(ctx.exception.status, 409)
        self.assertEqual(ctx.exception.reason, "REVISION_MISMATCH")
        self.assertFalse(ctx.exception.is_retryable)


if __name__ == "__main__":
    unittest.main()
