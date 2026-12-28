#!/usr/bin/env python3
import io
import json
import os
import re
import subprocess
import sys
import tokenize
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
RATCHET_PATH = Path(__file__).resolve().parent / "comment-ratchet.json"
EXTENSIONS = (".rs", ".sh", ".py", ".ts", ".js", ".mjs")
IGNORE_DIRS = {
    ".git",
    "target",
    "node_modules",
    "dist",
    ".venv",
    "__pycache__",
    ".agents",
    ".claude",
    ".codex",
}

SH_DIRECTIVE_RE = re.compile(r"^#\s*shellcheck\s+(?:disable|source|shell)=")
PY_DIRECTIVE_RE = re.compile(
    r"^#\s*(?:noqa(?:\b|:)|type:\s*ignore\b|pylint:\s*|pragma:\s*no\s+cover\b|fmt:\s*(?:off|on|skip)\b|ruff:\s*|mypy:\s*|pyright:\s*|isort:\s*)",
    re.IGNORECASE,
)
JS_DIRECTIVE_RE = re.compile(
    r"^(?://|/\*)\s*(?:@ts-(?:expect-error|ignore|nocheck|check)\b|oxlint-disable(?:-(?:next-)?line)?\b|eslint-disable(?:-(?:next-)?line)?\b|biome-ignore\b|prettier-ignore\b|c8\s+ignore\b|v8\s+ignore\b|istanbul\s+ignore\b)"
)
HEREDOC_RE = re.compile(r"<<(-?)\s*(?:\\([A-Za-z_][A-Za-z0-9_]*)|'([^']+)'|\"([^\"]+)\"|([A-Za-z_][A-Za-z0-9_]*))")


def is_rust_raw_string_start(src: str, i: int) -> bool:
    n = len(src)
    if src[i] == "r":
        j = i + 1
    elif src[i] in ("b", "c") and i + 1 < n and src[i + 1] == "r":
        j = i + 2
    else:
        return False
    if i > 0 and (src[i - 1].isalnum() or src[i - 1] == "_"):
        return False
    while j < n and src[j] == "#":
        j += 1
    return j < n and src[j] == '"'


def skip_rust_raw_string(src: str, i: int) -> int:
    n = len(src)
    j = i + 1 if src[i] == "r" else i + 2
    hashes = 0
    while j < n and src[j] == "#":
        hashes += 1
        j += 1
    j += 1
    closing = '"' + ("#" * hashes)
    end = src.find(closing, j)
    return n if end == -1 else end + len(closing)


def skip_quoted(src: str, i: int, quote: str) -> int:
    n = len(src)
    j = i + 1
    while j < n:
        if src[j] == "\\":
            j += 2
            continue
        if src[j] == quote:
            return j + 1
        j += 1
    return n


def is_rust_char_literal(src: str, i: int) -> bool:
    n = len(src)
    if i + 2 >= n:
        return False
    if src[i + 1] == "\\":
        j = i + 2
        while j < n and j < i + 14 and src[j] != "'" and src[j] != "\n":
            j += 1
        return j < n and src[j] == "'"
    return src[i + 1] != "'" and src[i + 1] != "\n" and src[i + 2] == "'"


def find_rust_comments(src: str) -> list[tuple[int, str]]:
    comments: list[tuple[int, str]] = []
    i = 0
    n = len(src)
    line = 1
    while i < n:
        ch = src[i]
        nxt = src[i + 1] if i + 1 < n else ""
        if ch in ("r", "b", "c") and is_rust_raw_string_start(src, i):
            end = skip_rust_raw_string(src, i)
            line += src.count("\n", i, end)
            i = end
            continue
        if ch in ("b", "c") and nxt == '"' and (i == 0 or not (src[i - 1].isalnum() or src[i - 1] == "_")):
            end = skip_quoted(src, i + 1, '"')
            line += src.count("\n", i, end)
            i = end
            continue
        if ch == '"':
            end = skip_quoted(src, i, '"')
            line += src.count("\n", i, end)
            i = end
            continue
        if (
            ch == "b"
            and nxt == "'"
            and (i == 0 or not (src[i - 1].isalnum() or src[i - 1] == "_"))
            and is_rust_char_literal(src, i + 1)
        ):
            end = skip_quoted(src, i + 1, "'")
            line += src.count("\n", i, end)
            i = end
            continue
        if ch == "'" and is_rust_char_literal(src, i):
            end = skip_quoted(src, i, "'")
            line += src.count("\n", i, end)
            i = end
            continue
        if ch == "/" and nxt == "/":
            start_line = line
            j = i + 2
            while j < n and src[j] != "\n":
                j += 1
            comments.append((start_line, src[i:j]))
            i = j
            continue
        if ch == "/" and nxt == "*":
            start_line = line
            depth = 1
            j = i + 2
            while j < n and depth > 0:
                if src[j] == "\n":
                    line += 1
                if src[j] == "/" and j + 1 < n and src[j + 1] == "*":
                    depth += 1
                    j += 2
                elif src[j] == "*" and j + 1 < n and src[j + 1] == "/":
                    depth -= 1
                    j += 2
                else:
                    j += 1
            comments.append((start_line, src[i:j]))
            i = j
            continue
        if ch == "\n":
            line += 1
        i += 1
    return comments


def find_python_comments(src: str) -> list[tuple[int, str]]:
    comments: list[tuple[int, str]] = []
    for tok in tokenize.generate_tokens(io.StringIO(src).readline):
        if tok.type != tokenize.COMMENT:
            continue
        line_no = tok.start[0]
        text = tok.string
        if line_no == 1 and text.startswith("#!"):
            continue
        if PY_DIRECTIVE_RE.match(text):
            continue
        comments.append((line_no, text))
    return comments


def find_shell_comments(src: str) -> list[tuple[int, str]]:
    comments: list[tuple[int, str]] = []
    lines = src.splitlines()
    heredocs: list[tuple[str, bool]] = []
    for line_no, line in enumerate(lines, 1):
        if heredocs:
            delim, strip_tabs = heredocs[0]
            candidate = line.lstrip("\t") if strip_tabs else line
            if candidate == delim:
                heredocs.pop(0)
            continue
        if line_no == 1 and line.startswith("#!"):
            continue
        in_single = False
        in_double = False
        escaped = False
        comment_idx = None
        i = 0
        n = len(line)
        while i < n:
            ch = line[i]
            if escaped:
                escaped = False
                i += 1
                continue
            if ch == "\\" and not in_single:
                escaped = True
                i += 1
                continue
            if ch == "'" and not in_double:
                in_single = not in_single
                i += 1
                continue
            if ch == '"' and not in_single:
                in_double = not in_double
                i += 1
                continue
            if not in_single and not in_double:
                if ch == "#" and (i == 0 or line[i - 1] in " \t;()|&"):
                    comment_idx = i
                    break
                if ch == "<" and i + 1 < n and line[i + 1] == "<":
                    if i + 2 < n and line[i + 2] == "<":
                        i += 3
                        continue
                    m = HEREDOC_RE.match(line, i)
                    if m:
                        delim = next(g for g in m.groups()[1:] if g is not None)
                        heredocs.append((delim, m.group(1) == "-"))
                        i = m.end()
                        continue
            i += 1
        if comment_idx is not None:
            text = line[comment_idx:]
            if not SH_DIRECTIVE_RE.match(text):
                comments.append((line_no, text))
    return comments


def find_js_comments(src: str) -> list[tuple[int, str]]:
    comments: list[tuple[int, str]] = []
    i = 0
    n = len(src)
    line = 1
    if src.startswith("#!"):
        nl = src.find("\n")
        if nl == -1:
            return []
        i = nl + 1
        line = 2

    prev_sig = ""
    expr_prev = set("([{:;,=!?&|+-*%^~<>")
    expr_words = {"return", "case", "throw", "typeof", "void", "delete", "in", "of", "yield", "await", "new", "else", "do"}

    def prev_token_allows_regex(pos: int) -> bool:
        k = pos - 1
        while k >= 0 and src[k] in " \t\r\n":
            k -= 1
        if k < 0:
            return True
        if src[k] in expr_prev:
            return True
        if src[k].isalnum() or src[k] in "_$":
            end = k + 1
            while k >= 0 and (src[k].isalnum() or src[k] in "_$"):
                k -= 1
            return src[k + 1 : end] in expr_words
        return False

    template_braces: list[int] = []
    while i < n:
        ch = src[i]
        nxt = src[i + 1] if i + 1 < n else ""
        if ch in ("'", '"'):
            end = skip_quoted(src, i, ch)
            line += src.count("\n", i, end)
            i = end
            prev_sig = ch
            continue
        if ch == "`":
            i += 1
            while i < n:
                if src[i] == "\\":
                    if i + 1 < n and src[i + 1] == "\n":
                        line += 1
                    i += 2
                    continue
                if src[i] == "`":
                    i += 1
                    break
                if src[i] == "$" and i + 1 < n and src[i + 1] == "{":
                    template_braces.append(1)
                    i += 2
                    break
                if src[i] == "\n":
                    line += 1
                i += 1
            continue
        if template_braces:
            if ch == "{":
                template_braces[-1] += 1
            elif ch == "}":
                template_braces[-1] -= 1
                if template_braces[-1] == 0:
                    template_braces.pop()
                    i += 1
                    while i < n:
                        if src[i] == "\\":
                            if i + 1 < n and src[i + 1] == "\n":
                                line += 1
                            i += 2
                            continue
                        if src[i] == "`":
                            i += 1
                            break
                        if src[i] == "$" and i + 1 < n and src[i + 1] == "{":
                            template_braces.append(1)
                            i += 2
                            break
                        if src[i] == "\n":
                            line += 1
                        i += 1
                    continue
        if ch == "/" and nxt == "/":
            start_line = line
            j = i + 2
            while j < n and src[j] != "\n":
                j += 1
            text = src[i:j]
            if not JS_DIRECTIVE_RE.match(text):
                comments.append((start_line, text))
            i = j
            continue
        if ch == "/" and nxt == "*":
            start_line = line
            end = src.find("*/", i + 2)
            j = n if end == -1 else end + 2
            text = src[i:j]
            line += src.count("\n", i, j)
            if not JS_DIRECTIVE_RE.match(text):
                comments.append((start_line, text))
            i = j
            continue
        if ch == "/" and prev_token_allows_regex(i):
            j = i + 1
            in_class = False
            while j < n and src[j] != "\n":
                if src[j] == "\\":
                    j += 2
                    continue
                if src[j] == "[":
                    in_class = True
                elif src[j] == "]":
                    in_class = False
                elif src[j] == "/" and not in_class:
                    j += 1
                    while j < n and src[j].isalpha():
                        j += 1
                    break
                j += 1
            i = j
            continue
        if ch == "\n":
            line += 1
        elif not ch.isspace():
            prev_sig = ch
        i += 1
    _ = prev_sig
    return comments


def find_comments(rel_path: str, src: str) -> list[tuple[int, str]]:
    if rel_path.endswith(".rs"):
        return find_rust_comments(src)
    if rel_path.endswith(".py"):
        return find_python_comments(src)
    if rel_path.endswith(".sh"):
        return find_shell_comments(src)
    if rel_path.endswith((".ts", ".js", ".mjs")):
        return find_js_comments(src)
    return []


def list_tracked_files(root: Path) -> list[str]:
    out = subprocess.check_output(["git", "-C", str(root), "ls-files"], text=True)
    result = []
    for rel in out.splitlines():
        if not rel or not rel.endswith(EXTENSIONS):
            continue
        if set(rel.split("/")) & IGNORE_DIRS:
            continue
        if (root / rel).is_file():
            result.append(rel)
    return sorted(result)


def scan_repo(root: Path) -> tuple[dict[str, int], dict[str, list[tuple[int, str]]]]:
    counts: dict[str, int] = {}
    details: dict[str, list[tuple[int, str]]] = {}
    for rel in list_tracked_files(root):
        src = (root / rel).read_text(encoding="utf-8")
        found = find_comments(rel, src)
        if found:
            counts[rel] = len(found)
            details[rel] = found
    return counts, details


def main(argv: list[str]) -> int:
    update = "--update" in argv
    init = "--init" in argv
    counts, details = scan_repo(REPO_ROOT)

    if update:
        existing: dict[str, int] = {}
        if RATCHET_PATH.is_file():
            existing = json.loads(RATCHET_PATH.read_text(encoding="utf-8"))
        if not init:
            for rel, count in sorted(counts.items()):
                prev = existing.get(rel, 0)
                if count > prev:
                    print(
                        f"Cannot ratchet up {rel} from {prev} to {count}. Remove new comments instead of raising the baseline.",
                        file=sys.stderr,
                    )
                    return 1
        RATCHET_PATH.write_text(json.dumps(counts, indent=2, sort_keys=True) + "\n", encoding="utf-8")
        print(f"Updated scripts/comment-ratchet.json ({len(counts)} files).")
        return 0

    ratchet: dict[str, int] = json.loads(RATCHET_PATH.read_text(encoding="utf-8"))
    problems: list[str] = []
    for rel in sorted(set(counts) | set(ratchet)):
        actual = counts.get(rel, 0)
        has_entry = rel in ratchet
        allowed = ratchet.get(rel, 0)
        if actual > allowed:
            first_line = details[rel][0][0]
            problems.append(
                f"{rel}:{first_line}: found {actual} comment(s), ratchet allows {allowed}. Remove comments or record decisions in docs/adr/."
            )
        elif has_entry and actual < allowed:
            problems.append(
                f"{rel}: ratchet allows {allowed} comment(s), but only {actual} remain. Run `python3 scripts/check-comments.py --update` to ratchet down."
            )

    if problems:
        print("Comment ratchet check failed:", file=sys.stderr)
        for problem in problems:
            print(f"  {problem}", file=sys.stderr)
        return 1

    print(f"Comment ratchet passed ({len(counts)} files with comments).")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
