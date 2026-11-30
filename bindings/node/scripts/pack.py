"""Build the SDK and host binary and pack both for offline installation."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory

sdk = Path(__file__).resolve().parents[1]
repo = sdk.parents[1]
sys.path.insert(0, str(repo / "scripts"))
from cargo_notices import write_notices

target = subprocess.check_output(["node", sdk / "platform.cjs"], text=True).strip()
triple = subprocess.check_output(["rustc", "--print", "host-tuple"], text=True).strip()
binary = sdk / "npm" / target
sdk_package = json.loads((sdk / "package.json").read_text(encoding="utf-8"))
binary_package = json.loads((binary / "package.json").read_text(encoding="utf-8"))
expected_name = f"{sdk_package['name']}-{target}"
expected_version = sdk_package["version"]
if (
    binary_package["name"] != expected_name
    or binary_package["version"] != expected_version
    or sdk_package["optionalDependencies"].get(expected_name) != expected_version
):
    raise RuntimeError(f"The SDK and native manifests must both reference {expected_name}@{expected_version}")

destination = Path(sys.argv[1]).resolve() if len(sys.argv) > 1 else sdk / "packages"
destination.mkdir(parents=True, exist_ok=True)
manifest = "bindings/node/native/Cargo.toml"
# npm's JavaScript entry point also works on Windows, where npm is a batch shim.
npm_cli = os.environ.get("npm_execpath")
npm = [os.environ.get("npm_node_execpath", "node"), npm_cli] if npm_cli else ["npm"]
subprocess.run([*npm, "run", "build:release"], cwd=sdk, check=True)
subprocess.run(["cargo", "fetch", "--locked", "--manifest-path", manifest], cwd=repo, check=True)


def pack(location, required):
    packed = json.loads(subprocess.check_output(
        [*npm, "pack", "--ignore-scripts", "--json", "--pack-destination", destination], cwd=location
    ))[0]
    files = {file["path"] for file in packed["files"]}
    if not required <= files:
        raise RuntimeError(f"Missing files in {packed['filename']}: {required - files}")
    print(destination / packed["filename"])


# Pack in a fresh directory so files from a previous build cannot enter the release.
with TemporaryDirectory() as temp:
    staging = Path(temp)
    for name in ("package.json", "huggler.node"):
        shutil.copy2(binary / name, staging / name)
    write_notices(repo, staging / "notices", triple, [], manifest=manifest, component="Node SDK")
    pack(staging, {"huggler.node", "notices/LICENSE.txt", "notices/Rust-library.html", "notices/Third-party notices.txt"})
pack(sdk, {"dist/index.js", "dist/index.d.ts", "platform.cjs", "LICENSE"})
