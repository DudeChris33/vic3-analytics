"""Prepare the two inputs for `victoria3-etl gentokens`.

`tokens.json` is derived by melt-alignment: the SAME save is read twice, once
as binary tokens and once as plaintext, and wherever the binary side is a token
id and the text side is a field name, that name IS the id's name (see
`gen_tokens` in src/main.rs).

This script turns the two raw `.v3` saves in this directory into the flat inputs
that subcommand expects:
  - `_gamestate.bin`  : the binary `gamestate` member, inflated from the zip save
  - `_text_body.txt`  : the plaintext save with its 24-byte `SAV...` header stripped

Both `.v3` saves must be the SAME game exported two ways (here: Snowpeak Dominion
1193.03.29). A `.v3` is `SAV` + a one-line header, then either plaintext PDX
(text export) or a PK-zip containing a binary `gamestate` (compressed export).

Usage:
    python tokens/extract.py
    cargo run --release -- gentokens          # writes ../tokens.json
"""

import glob
import io
import os
import sys
import zipfile

HERE = os.path.dirname(os.path.abspath(__file__))


def find(prefix: str) -> str:
    hits = sorted(glob.glob(os.path.join(HERE, prefix + "*.v3")))
    if not hits:
        sys.exit(f"no {prefix}*.v3 save found in {HERE}")
    return hits[0]


def main() -> None:
    text_path = find("text_")
    zip_path = find("zip_")

    # Text save: drop the `SAV...\n` header line, keep the plaintext body.
    raw = open(text_path, "rb").read()
    body = raw[raw.index(b"\n") + 1:]
    open(os.path.join(HERE, "_text_body.txt"), "wb").write(body)
    print(f"text  {os.path.basename(text_path)} -> _text_body.txt ({len(body):,} bytes)")

    # Compressed save: skip the header to the PK zip, extract the binary gamestate.
    zraw = open(zip_path, "rb").read()
    zf = zipfile.ZipFile(io.BytesIO(zraw[zraw.index(b"PK\x03\x04"):]))
    gs = zf.read("gamestate")
    open(os.path.join(HERE, "_gamestate.bin"), "wb").write(gs)
    print(f"zip   {os.path.basename(zip_path)} -> _gamestate.bin ({len(gs):,} bytes)")


if __name__ == "__main__":
    main()
