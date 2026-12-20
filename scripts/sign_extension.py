#!/usr/bin/env python3
"""Sign one self-contained Mondrian extension. Requires cryptography >= 40."""
import argparse
from base64 import b64encode
from getpass import getpass
import json
from pathlib import Path

from cryptography.exceptions import UnsupportedAlgorithm
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
from cryptography.hazmat.primitives.serialization import load_pem_private_key


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("manifest", type=Path)
    parser.add_argument("output", type=Path, help="new signed JSON file")
    parser.add_argument("--key", required=True, type=Path, help="Ed25519 private PEM")
    parser.add_argument("--encrypted", action="store_true", help="prompt for key passphrase")
    args = parser.parse_args()
    limit = 1024 * 1024
    with args.manifest.open("rb") as source:
        raw = source.read(limit + 1)
    if len(raw) > limit:
        parser.error("manifest exceeds 1 MiB")
    manifest = raw.decode("utf-8")
    package = json.loads(manifest)
    if not isinstance(package, dict) or "api" not in package or "manifest" in package:
        parser.error("expected an unsigned extension manifest")
    password = getpass("Key passphrase: ").encode() if args.encrypted else None
    try:
        key = load_pem_private_key(args.key.read_bytes(), password=password)
    except (ValueError, TypeError, UnsupportedAlgorithm):
        parser.error("cannot load private PEM; check key and passphrase")
    if not isinstance(key, Ed25519PrivateKey):
        parser.error("expected an Ed25519 key")
    publisher = b64encode(key.public_key().public_bytes_raw()).decode("ascii")
    signature = key.sign(b"mondrian.extension.v1\0" + raw)
    envelope = dict(publisher=publisher, ed25519=b64encode(signature).decode("ascii"),
                    manifest=manifest)
    data = json.dumps(envelope, ensure_ascii=False, separators=(",", ":")).encode()
    if len(data) > limit:
        parser.error("signed package exceeds 1 MiB")
    with args.output.open("xb") as target:
        target.write(data)
    print(publisher)


if __name__ == "__main__":
    main()
