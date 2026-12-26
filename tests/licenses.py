"""Prints the licenses of everything that is linked into a release."""
import json
import pathlib
import subprocess

print("""The guest folder has a Linux 6.12.123 kernel (GPL-2.0) and drivers built from it.
Its source is attached to each release; how it is changed and built is in
kernel/ and guest/ of https://github.com/claudehenchoz/kobo-emu.

kobo-emu contains these Rust packages:""")
command = ["cargo", "metadata", "--format-version=1", "--locked", "--manifest-path=host/Cargo.toml",
           "--filter-platform=x86_64-unknown-linux-gnu"]
packages = json.loads(subprocess.check_output(command))["packages"]
for p in sorted(packages, key=lambda p: p["name"]):
    if p["name"] == "kobo-emu":
        continue
    print(f"\n{'=' * 78}\n{p['name']} {p['version']}: {p['license'] or 'see below'}\n{p['repository'] or ''}")
    folder = pathlib.Path(p["manifest_path"]).parent
    for file in sorted(folder.iterdir()):
        if file.is_file() and file.name.upper().startswith(("LICENSE", "LICENCE", "COPYING", "NOTICE", "UNLICENSE")):
            print(f"\n--- {file.name}\n{file.read_text(errors='replace').strip()}")
