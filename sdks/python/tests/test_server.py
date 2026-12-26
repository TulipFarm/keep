import asyncio
import inspect
import os
import time

import pytest

from keep_sdk import SEARCH_SOURCE_LIMIT, AsyncKeepClient, ErrorCode, KeepClient, KeepError

ENDPOINT = os.environ.get("KEEP_E2E_URL", "")

if not ENDPOINT:
    pytest.skip("KEEP_E2E_URL is not set. Run scripts/sdk-e2e.sh", allow_module_level=True)


class Blocking:
    def __init__(self, loop, target):
        self._loop = loop
        self._target = target

    def __getattr__(self, name):
        value = getattr(self._target, name)
        if not callable(value):
            return Blocking(self._loop, value)

        def call(*args, **kwargs):
            result = value(*args, **kwargs)
            if inspect.isawaitable(result):
                return self._loop.run_until_complete(result)
            return Blocking(self._loop, result)

        return call


@pytest.fixture(params=["sync", "async"])
def root(request):
    if request.param == "sync":
        with KeepClient(ENDPOINT) as client:
            yield request.param, client
        return
    loop = asyncio.new_event_loop()
    client = AsyncKeepClient(ENDPOINT)
    yield request.param, Blocking(loop, client)
    loop.run_until_complete(client.aclose())
    loop.close()


def test_bulk_import_is_followed_to_the_end(root):
    name, client = root
    keep = client.for_scope({"user": f"py-{name}", "project": "harbour"})
    first = keep.knowledge.ingest_batch(
        idempotency_key="import",
        documents=[
            {"source_id": f"{name}-berths", "text": "Berth 4 is closed for dredging until May."},
            {
                "source_id": f"{name}-radio",
                "episodes": [{"speaker": "Tomas", "text": "The pilot boat leaves at six."}],
            },
            {"source_id": f"{name}-empty"},
        ],
    )
    assert [d["state"] for d in first["documents"]] == ["stored", "stored", "failed"]
    operation_id = first["operationId"]

    last = keep.knowledge.ingest_batch(operation_id=operation_id, documents=[], final=True)
    assert last["closed"] is True

    deadline = time.monotonic() + 15
    operation = keep.knowledge.operation(operation_id=operation_id)
    while operation["state"] != "complete" and time.monotonic() < deadline:
        time.sleep(0.1)
        operation = keep.knowledge.operation(operation_id=operation_id)
    assert operation["state"] == "complete"
    assert operation["counts"] == {
        "total": 3,
        "stored": 0,
        "indexed": 2,
        "unchanged": 0,
        "failed": 1,
    }


def test_context_from_a_long_source_list(root):
    name, client = root
    keep = client.for_scope({"user": f"py-{name}", "project": "harbour"})
    keep.knowledge.ingest(
        source_id=f"{name}-gate",
        text="The north gate is locked after nine at night.",
        priority="interactive",
    )
    source_ids = [f"none-{n}" for n in range(SEARCH_SOURCE_LIMIT - 1)] + [f"{name}-gate"]
    found = keep.knowledge.context(
        query="When is the north gate locked?", source_ids=source_ids, include=["excerpts"]
    )
    assert found["status"] == "ok"
    assert "locked after nine" in found["text"]
    assert found["sources"][0]["source_id"] == f"{name}-gate"

    nothing = keep.knowledge.context(query="north gate", source_ids=[])
    assert nothing["status"] == "nothing_relevant"


def test_typed_entries(root):
    name, client = root
    keep = client.for_scope({"user": f"py-{name}", "project": "harbour"})
    path = "/topics/rules.md"
    added = keep.memory.add_entry(
        path=path,
        text="Never schedule a tug after ten at night.",
        kind="rule",
        fields={"run": "r1"},
    )
    assert added["created"] is True
    entry_id = added["entry"]["entryId"]

    updated = keep.memory.update_entry(path=path, entry_id=entry_id, kind="policy")
    assert updated["entry"]["kind"] == "policy"
    assert updated["entry"]["fields"] == {"run": "r1"}

    listed = keep.memory.list_entries(path=path, kind="policy")
    assert [e["entryId"] for e in listed["entries"]] == [entry_id]

    removed = keep.memory.remove_entries(path=path, entry_ids=[entry_id])
    assert removed["removed"] == [entry_id]


def test_deleting_a_scope_leaves_the_others(root):
    name, client = root
    user = f"py-{name}-omar"
    for project in ("old", "new"):
        client.for_scope({"user": user, "project": project}).memory.write(
            path="/topics/a.md", text="# A\n"
        )
    scope = {"user": user, "project": "old"}
    with pytest.raises(KeepError) as refused:
        client.delete_scope(scope=scope, confirm="old")
    assert refused.value.code == ErrorCode.INVALID

    gone = client.delete_scope(scope=scope, confirm=f"user:{user}/project:old")
    assert gone["memory"]["files"] == 1
    kept = client.for_scope({"user": user, "project": "new"}).memory.list()
    assert len(kept["files"]) == 1
