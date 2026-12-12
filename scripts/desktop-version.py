"""Print the agreed desktop release version for the Package workflow."""

import json
import re
import sys
import tomllib


CARGO = "gui/src-tauri/Cargo.toml"
TAURI = "gui/src-tauri/tauri.conf.json"
RELEASE = re.compile(r"(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){2}")


def validate(path, value):
    if not isinstance(value, str) or not RELEASE.fullmatch(value):
        sys.exit(f"{path}: expected a stable major.minor.patch version")
    return value


def cargo_version():
    try:
        with open(CARGO, "rb") as file:
            config = tomllib.load(file)
    except (OSError, ValueError) as error:
        sys.exit(f"{CARGO}: {error}")

    package = config.get("package")
    if not isinstance(package, dict) or "version" not in package:
        sys.exit(f"{CARGO}: missing [package].version")
    return validate(CARGO, package["version"])


def reject_json_constant(token):
    raise ValueError(f"invalid JSON constant: {token}")


def tauri_version():
    try:
        with open(TAURI, encoding="utf-8") as file:
            # Tuples preserve duplicate object keys and distinguish objects from arrays.
            config = json.load(file, object_pairs_hook=tuple, parse_constant=reject_json_constant)
    except (OSError, ValueError) as error:
        sys.exit(f"{TAURI}: {error}")

    if not isinstance(config, tuple):
        sys.exit(f"{TAURI}: expected a top-level object")
    versions = [value for key, value in config if key == "version"]
    if len(versions) != 1:
        sys.exit(f"{TAURI}: expected exactly one top-level version")
    return validate(TAURI, versions[0])


if __name__ == "__main__":
    cargo = cargo_version()
    tauri = tauri_version()
    if cargo != tauri:
        sys.exit(f"Desktop version mismatch: {CARGO} = {cargo}, {TAURI} = {tauri}")
    # Avoid a CR from Windows line endings in Bash command substitution.
    sys.stdout.write(cargo)
