from __future__ import annotations

import json
import urllib.error
import urllib.parse
import urllib.request
from typing import Any, Callable

from .errors import ErrorCode, KeepError, UnavailableReason

try:
    import httpx
except ImportError:
    httpx = None  # type: ignore[assignment]


FORGET_SOURCES_LIMIT = 1000
SOURCE_ALLOWLIST_LIMIT = 1000
SEARCH_SOURCE_LIMIT = 20_000
INGEST_BATCH_LIMIT = 1000

Scope = dict[str, Any]
SyncTransport = Callable[[str, str, dict[str, str], bytes | None, float], tuple[int, str]]


def _validate_origin(raw: str) -> str:
    parsed = urllib.parse.urlsplit(raw.strip())
    if (
        parsed.scheme not in ("http", "https")
        or not parsed.netloc
        or parsed.username is not None
        or parsed.password is not None
        or parsed.query != ""
        or parsed.fragment != ""
        or parsed.path not in ("", "/")
    ):
        raise ValueError(
            "endpoint must be an HTTP(S) origin without credentials, query, fragment, or path"
        )
    return f"{parsed.scheme}://{parsed.netloc}"


def _clean_payload(payload: dict[str, Any], default_scope: Scope | None) -> dict[str, Any]:
    out = {k: v for k, v in payload.items() if v is not None}
    if "scope" not in out and default_scope is not None:
        out["scope"] = default_scope
    return out


def _decode_response(status: int, text: str) -> Any:
    try:
        parsed = json.loads(text) if text else {}
    except json.JSONDecodeError as exc:
        raise KeepError.unavailable(
            UnavailableReason.INVALID_RESPONSE,
            f"non-JSON response ({status})",
            status=status,
        ) from exc

    if not (200 <= status < 300):
        err_obj = parsed.get("error") if isinstance(parsed, dict) else None
        if isinstance(err_obj, dict):
            raise KeepError.api(
                status=status,
                code=ErrorCode.parse(err_obj.get("code")),
                message=str(err_obj.get("message") or f"HTTP {status}"),
                reason=err_obj.get("reason") if isinstance(err_obj.get("reason"), str) else None,
                details=err_obj.get("details"),
            )
        if status == 503:
            raise KeepError.unavailable(
                UnavailableReason.NOT_READY,
                f"service unavailable ({status})",
                status=status,
            )
        raise KeepError.api(
            status=status,
            code=ErrorCode.UNKNOWN,
            message=f"HTTP {status}",
            details=parsed,
        )
    return parsed


def _urllib_transport(
    method: str,
    url: str,
    headers: dict[str, str],
    body: bytes | None,
    timeout: float,
) -> tuple[int, str]:
    req = urllib.request.Request(url, data=body, headers=headers, method=method)
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            return resp.status, resp.read().decode("utf-8", errors="replace")
    except urllib.error.HTTPError as err:
        return err.code, err.read().decode("utf-8", errors="replace")
    except TimeoutError as err:
        raise KeepError.unavailable(UnavailableReason.TIMEOUT, str(err)) from err
    except urllib.error.URLError as err:
        reason = (
            UnavailableReason.TIMEOUT
            if isinstance(err.reason, TimeoutError)
            else UnavailableReason.UNREACHABLE
        )
        raise KeepError.unavailable(reason, str(err.reason)) from err


class MemoryClient:
    def __init__(self, client: KeepClient) -> None:
        self._client = client

    def context(self, **kwargs: Any) -> dict[str, Any]:
        return self._client.post_json("/v1/memory/context", kwargs)

    def list(self, **kwargs: Any) -> dict[str, Any]:
        return self._client.post_json("/v1/memory/list", kwargs)

    def read(self, **kwargs: Any) -> dict[str, Any]:
        return self._client.post_json("/v1/memory/read", kwargs)

    def write(self, **kwargs: Any) -> dict[str, Any]:
        return self._client.post_json("/v1/memory/write", kwargs)

    def update_metadata(self, **kwargs: Any) -> dict[str, Any]:
        return self._client.post_json("/v1/memory/update_metadata", kwargs)

    def history(self, **kwargs: Any) -> dict[str, Any]:
        return self._client.post_json("/v1/memory/history", kwargs)

    def undo(self, **kwargs: Any) -> dict[str, Any]:
        return self._client.post_json("/v1/memory/undo", kwargs)

    def delete(self, **kwargs: Any) -> dict[str, Any]:
        return self._client.post_json("/v1/memory/delete", kwargs)

    def restore(self, **kwargs: Any) -> dict[str, Any]:
        return self._client.post_json("/v1/memory/restore", kwargs)

    def forget(self, **kwargs: Any) -> dict[str, Any]:
        return self._client.post_json("/v1/memory/forget", kwargs)

    def add_entry(self, **kwargs: Any) -> dict[str, Any]:
        return self._client.post_json("/v1/memory/entry_add", kwargs)

    def list_entries(self, **kwargs: Any) -> dict[str, Any]:
        return self._client.post_json("/v1/memory/entry_list", kwargs)

    def update_entry(self, **kwargs: Any) -> dict[str, Any]:
        return self._client.post_json("/v1/memory/entry_update", kwargs)

    def remove_entries(self, **kwargs: Any) -> dict[str, Any]:
        return self._client.post_json("/v1/memory/entry_remove", kwargs)

    def export(self, **kwargs: Any) -> dict[str, Any]:
        return self._client.post_json("/v1/memory/export", kwargs)


class KnowledgeClient:
    def __init__(self, client: KeepClient) -> None:
        self._client = client

    def ingest(self, **kwargs: Any) -> dict[str, Any]:
        return self._client.post_json("/v1/knowledge/ingest", kwargs)

    def ingest_batch(self, **kwargs: Any) -> dict[str, Any]:
        return self._client.post_json("/v1/knowledge/ingest_batch", kwargs)

    def operation(self, **kwargs: Any) -> dict[str, Any]:
        return self._client.post_json("/v1/knowledge/operation", kwargs)

    def context(self, **kwargs: Any) -> dict[str, Any]:
        return self._client.post_json("/v1/knowledge/context", kwargs)

    def search(self, **kwargs: Any) -> dict[str, Any]:
        return self._client.post_json("/v1/knowledge/search", kwargs)

    def fetch(self, **kwargs: Any) -> dict[str, Any]:
        return self._client.post_json("/v1/knowledge/fetch", kwargs)

    def cite(self, **kwargs: Any) -> dict[str, Any]:
        return self._client.post_json("/v1/knowledge/cite", kwargs)

    def index(self, **kwargs: Any) -> dict[str, Any]:
        return self._client.post_json("/v1/knowledge/index", kwargs)

    def traverse(self, **kwargs: Any) -> dict[str, Any]:
        return self._client.post_json("/v1/knowledge/traverse", kwargs)

    def status(self, **kwargs: Any) -> dict[str, Any]:
        return self._client.post_json("/v1/knowledge/status", kwargs)

    def summarize(self, **kwargs: Any) -> dict[str, Any]:
        return self._client.post_json("/v1/knowledge/summarize", kwargs)

    def forget_source(self, **kwargs: Any) -> dict[str, Any]:
        return self._client.post_json("/v1/knowledge/forget_source", kwargs)

    def forget_sources(self, **kwargs: Any) -> dict[str, Any]:
        return self._client.post_json("/v1/knowledge/forget_sources", kwargs)

    def rebuild_projection(self, **kwargs: Any) -> dict[str, Any]:
        return self._client.post_json("/v1/knowledge/rebuild_projection", kwargs)


class KeepClient:
    def __init__(
        self,
        endpoint: str,
        *,
        token: str | None = None,
        timeout: float = 60.0,
        default_scope: Scope | None = None,
        transport: SyncTransport | None = None,
    ) -> None:
        self.endpoint = _validate_origin(endpoint)
        self._token = token.strip() if token and token.strip() else None
        self._timeout = timeout
        self._default_scope = default_scope
        self._transport = transport
        self._httpx_client = httpx.Client(timeout=timeout) if (httpx is not None and transport is None) else None
        self.memory = MemoryClient(self)
        self.knowledge = KnowledgeClient(self)

    def close(self) -> None:
        if self._httpx_client is not None:
            self._httpx_client.close()

    def __enter__(self) -> KeepClient:
        return self

    def __exit__(self, *args: Any) -> None:
        self.close()

    def for_scope(self, scope: Scope) -> KeepClient:
        return KeepClient(
            self.endpoint,
            token=self._token,
            timeout=self._timeout,
            default_scope=scope,
            transport=self._transport,
        )

    def delete_scope(self, **kwargs: Any) -> dict[str, Any]:
        return self.post_json("/v1/scope/delete", kwargs)

    def health(self) -> dict[str, Any]:
        return self.get_json("/v1/health")

    def live(self) -> dict[str, Any]:
        return self.get_json("/v1/health/live")

    def ready(self) -> dict[str, Any]:
        return self.get_json("/v1/health/ready")

    def tools(self) -> list[dict[str, Any]]:
        return list(self.get_json("/v1/tools").get("tools", []))

    def _headers(self, has_body: bool) -> dict[str, str]:
        headers = {"accept": "application/json"}
        if has_body:
            headers["content-type"] = "application/json"
        if self._token:
            headers["authorization"] = f"Bearer {self._token}"
        return headers

    def get_json(self, path: str) -> Any:
        return self._request("GET", path, None)

    def post_json(self, path: str, body: dict[str, Any]) -> Any:
        payload = _clean_payload(body, self._default_scope)
        return self._request("POST", path, payload)

    def _request(self, method: str, path: str, body: dict[str, Any] | None) -> Any:
        url = f"{self.endpoint}{path}"
        headers = self._headers(body is not None)
        encoded = json.dumps(body).encode("utf-8") if body is not None else None
        if self._transport is not None:
            status, text = self._transport(method, url, headers, encoded, self._timeout)
        elif self._httpx_client is not None:
            try:
                resp = self._httpx_client.request(method, url, headers=headers, content=encoded)
                status, text = resp.status_code, resp.text
            except httpx.TimeoutException as err:
                raise KeepError.unavailable(UnavailableReason.TIMEOUT, str(err)) from err
            except httpx.HTTPError as err:
                raise KeepError.unavailable(UnavailableReason.UNREACHABLE, str(err)) from err
        else:
            status, text = _urllib_transport(method, url, headers, encoded, self._timeout)
        return _decode_response(status, text)


class AsyncMemoryClient:
    def __init__(self, client: AsyncKeepClient) -> None:
        self._client = client

    async def context(self, **kwargs: Any) -> dict[str, Any]:
        return await self._client.post_json("/v1/memory/context", kwargs)

    async def list(self, **kwargs: Any) -> dict[str, Any]:
        return await self._client.post_json("/v1/memory/list", kwargs)

    async def read(self, **kwargs: Any) -> dict[str, Any]:
        return await self._client.post_json("/v1/memory/read", kwargs)

    async def write(self, **kwargs: Any) -> dict[str, Any]:
        return await self._client.post_json("/v1/memory/write", kwargs)

    async def update_metadata(self, **kwargs: Any) -> dict[str, Any]:
        return await self._client.post_json("/v1/memory/update_metadata", kwargs)

    async def history(self, **kwargs: Any) -> dict[str, Any]:
        return await self._client.post_json("/v1/memory/history", kwargs)

    async def undo(self, **kwargs: Any) -> dict[str, Any]:
        return await self._client.post_json("/v1/memory/undo", kwargs)

    async def delete(self, **kwargs: Any) -> dict[str, Any]:
        return await self._client.post_json("/v1/memory/delete", kwargs)

    async def restore(self, **kwargs: Any) -> dict[str, Any]:
        return await self._client.post_json("/v1/memory/restore", kwargs)

    async def forget(self, **kwargs: Any) -> dict[str, Any]:
        return await self._client.post_json("/v1/memory/forget", kwargs)

    async def add_entry(self, **kwargs: Any) -> dict[str, Any]:
        return await self._client.post_json("/v1/memory/entry_add", kwargs)

    async def list_entries(self, **kwargs: Any) -> dict[str, Any]:
        return await self._client.post_json("/v1/memory/entry_list", kwargs)

    async def update_entry(self, **kwargs: Any) -> dict[str, Any]:
        return await self._client.post_json("/v1/memory/entry_update", kwargs)

    async def remove_entries(self, **kwargs: Any) -> dict[str, Any]:
        return await self._client.post_json("/v1/memory/entry_remove", kwargs)

    async def export(self, **kwargs: Any) -> dict[str, Any]:
        return await self._client.post_json("/v1/memory/export", kwargs)


class AsyncKnowledgeClient:
    def __init__(self, client: AsyncKeepClient) -> None:
        self._client = client

    async def ingest(self, **kwargs: Any) -> dict[str, Any]:
        return await self._client.post_json("/v1/knowledge/ingest", kwargs)

    async def ingest_batch(self, **kwargs: Any) -> dict[str, Any]:
        return await self._client.post_json("/v1/knowledge/ingest_batch", kwargs)

    async def operation(self, **kwargs: Any) -> dict[str, Any]:
        return await self._client.post_json("/v1/knowledge/operation", kwargs)

    async def context(self, **kwargs: Any) -> dict[str, Any]:
        return await self._client.post_json("/v1/knowledge/context", kwargs)

    async def search(self, **kwargs: Any) -> dict[str, Any]:
        return await self._client.post_json("/v1/knowledge/search", kwargs)

    async def fetch(self, **kwargs: Any) -> dict[str, Any]:
        return await self._client.post_json("/v1/knowledge/fetch", kwargs)

    async def cite(self, **kwargs: Any) -> dict[str, Any]:
        return await self._client.post_json("/v1/knowledge/cite", kwargs)

    async def index(self, **kwargs: Any) -> dict[str, Any]:
        return await self._client.post_json("/v1/knowledge/index", kwargs)

    async def traverse(self, **kwargs: Any) -> dict[str, Any]:
        return await self._client.post_json("/v1/knowledge/traverse", kwargs)

    async def status(self, **kwargs: Any) -> dict[str, Any]:
        return await self._client.post_json("/v1/knowledge/status", kwargs)

    async def summarize(self, **kwargs: Any) -> dict[str, Any]:
        return await self._client.post_json("/v1/knowledge/summarize", kwargs)

    async def forget_source(self, **kwargs: Any) -> dict[str, Any]:
        return await self._client.post_json("/v1/knowledge/forget_source", kwargs)

    async def forget_sources(self, **kwargs: Any) -> dict[str, Any]:
        return await self._client.post_json("/v1/knowledge/forget_sources", kwargs)

    async def rebuild_projection(self, **kwargs: Any) -> dict[str, Any]:
        return await self._client.post_json("/v1/knowledge/rebuild_projection", kwargs)


class AsyncKeepClient:
    def __init__(
        self,
        endpoint: str,
        *,
        token: str | None = None,
        timeout: float = 60.0,
        default_scope: Scope | None = None,
    ) -> None:
        if httpx is None:
            raise RuntimeError("AsyncKeepClient requires httpx (`pip install httpx`)")
        self.endpoint = _validate_origin(endpoint)
        self._token = token.strip() if token and token.strip() else None
        self._timeout = timeout
        self._default_scope = default_scope
        self._client = httpx.AsyncClient(timeout=timeout)
        self.memory = AsyncMemoryClient(self)
        self.knowledge = AsyncKnowledgeClient(self)

    async def aclose(self) -> None:
        await self._client.aclose()

    async def __aenter__(self) -> AsyncKeepClient:
        return self

    async def __aexit__(self, *args: Any) -> None:
        await self.aclose()

    def for_scope(self, scope: Scope) -> AsyncKeepClient:
        return AsyncKeepClient(
            self.endpoint,
            token=self._token,
            timeout=self._timeout,
            default_scope=scope,
        )

    async def delete_scope(self, **kwargs: Any) -> dict[str, Any]:
        return await self.post_json("/v1/scope/delete", kwargs)

    async def health(self) -> dict[str, Any]:
        return await self.get_json("/v1/health")

    async def live(self) -> dict[str, Any]:
        return await self.get_json("/v1/health/live")

    async def ready(self) -> dict[str, Any]:
        return await self.get_json("/v1/health/ready")

    async def tools(self) -> list[dict[str, Any]]:
        res = await self.get_json("/v1/tools")
        return list(res.get("tools", []))

    def _headers(self, has_body: bool) -> dict[str, str]:
        headers = {"accept": "application/json"}
        if has_body:
            headers["content-type"] = "application/json"
        if self._token:
            headers["authorization"] = f"Bearer {self._token}"
        return headers

    async def get_json(self, path: str) -> Any:
        return await self._request("GET", path, None)

    async def post_json(self, path: str, body: dict[str, Any]) -> Any:
        payload = _clean_payload(body, self._default_scope)
        return await self._request("POST", path, payload)

    async def _request(self, method: str, path: str, body: dict[str, Any] | None) -> Any:
        url = f"{self.endpoint}{path}"
        headers = self._headers(body is not None)
        encoded = json.dumps(body).encode("utf-8") if body is not None else None
        try:
            resp = await self._client.request(method, url, headers=headers, content=encoded)
        except httpx.TimeoutException as err:
            raise KeepError.unavailable(UnavailableReason.TIMEOUT, str(err)) from err
        except httpx.HTTPError as err:
            raise KeepError.unavailable(UnavailableReason.UNREACHABLE, str(err)) from err
        return _decode_response(resp.status_code, resp.text)
