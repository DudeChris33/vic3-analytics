"""Scan a melted Jomini/Clausewitz savegame text file and map every
category (nesting path) to the set of unique field names seen directly
under it.

A "category" is the path of keys leading to a block, with array
indices normalized to "0" so that e.g. provinces/0, provinces/1, ...
collapse into a single category "provinces/0".

Elements directly inside a "database" field are always id-keyed
collections in this format (e.g. country_manager/database/0,
building_manager/database/0), so for those the index is given a
descriptive placeholder instead of a bare "0", e.g.
country_manager/database/<country_id>,
building_manager/database/<building_id>. The id name is inferred from
whatever key holds the "database" field (stripping a trailing
"_manager" and singularizing). Indices anywhere else stay as "0".

Usage:
    python unique_fields.py [input_path] [output_path]

Defaults: input_path=gamestate.txt, output_path=fields.txt (both relative
to this script's directory).
"""

import re
import sys
from collections import defaultdict
from pathlib import Path

TOKEN_RE = re.compile(r'"[^"]*"|[{}=]|[^\s{}=]+')
INT_RE = re.compile(r"-?\d+")


def singularize(word: str) -> str:
    if word.endswith("ies"):
        return word[:-3] + "y"
    if word.endswith(("ses", "xes", "ches", "shes")):
        return word[:-2]
    if word.endswith("s") and not word.endswith("ss"):
        return word[:-1]
    return word


def database_id_placeholder(stack: list[str]) -> str:
    # stack[-1] == "database"; stack[-2] is whatever holds it, e.g.
    # "country_manager" or "states".
    parent = stack[-2] if len(stack) >= 2 else "item"
    if parent.endswith("_manager"):
        parent = parent[: -len("_manager")]
    return f"<{singularize(parent)}_id>"


def normalize(key: str, stack: list[str]) -> str:
    if stack and stack[-1] == "database":
        return database_id_placeholder(stack)
    return "0" if INT_RE.fullmatch(key) else key


def category_str(stack: list[str]) -> str:
    return "/".join(stack) if stack else "root"


def build_field_map(text: str) -> dict[str, dict[str, None]]:
    # dict[str, None] used as an insertion-ordered set (values unused).
    fields: dict[str, dict[str, None]] = defaultdict(dict)
    stack: list[str] = []

    tokens = (m.group(0) for m in TOKEN_RE.finditer(text))
    pending: list[str] = []

    def next_tok():
        if pending:
            return pending.pop()
        return next(tokens, None)

    def peek_tok():
        if not pending:
            tok = next(tokens, None)
            if tok is None:
                return None
            pending.append(tok)
        return pending[-1]

    while True:
        tok = next_tok()
        if tok is None:
            break

        if tok == "}":
            if stack:
                stack.pop()
            continue

        if tok == "{":
            # Anonymous array element (block with no key).
            key = (
                database_id_placeholder(stack)
                if stack and stack[-1] == "database"
                else "0"
            )
            fields[category_str(stack)][key] = None
            stack.append(key)
            continue

        if tok == "=":
            # Stray '=' with no preceding key; ignore.
            continue

        nxt = peek_tok()
        if nxt == "=":
            next_tok()  # consume '='
            key = normalize(tok, stack)
            fields[category_str(stack)][key] = None

            val = peek_tok()
            if val == "{":
                next_tok()  # consume '{'
                stack.append(key)
            else:
                next_tok()  # consume scalar value
        # else: bare scalar array element, no key to record
        # (tok already consumed above)

    return fields


def main() -> None:
    here = Path(__file__).resolve().parent
    in_path = Path(sys.argv[1]) if len(sys.argv) > 1 else here / "gamestate.txt"
    out_path = Path(sys.argv[2]) if len(sys.argv) > 2 else here / "fields.txt"

    text = in_path.read_text(encoding="utf-8", errors="replace")
    fields = build_field_map(text)

    def emit(f, path: str) -> None:
        for name in fields.get(path, ()):
            child = name if path == "root" else f"{path}/{name}"
            f.write(f"{child}\n")
            emit(f, child)

    with out_path.open("w", encoding="utf-8") as f:
        emit(f, "root")

    print(f"Categories: {len(fields)}")
    print(f"Wrote {out_path}")


if __name__ == "__main__":
    main()
