#!/usr/bin/env python3
"""Config-only stdio app-server fixture based on Codex CLI 0.172.0."""
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys



# Decode only the sections and primitive values used by this recorded scenario.
def read_toml(path):
    config = {}
    section = config
    for raw_line in path.read_text().splitlines() if path.is_file() else ():
        line = raw_line.strip()
        if not line or line.startswith("#"):
            continue
        if line.startswith("["):
            section = config
            for key in re.findall(r'"[^"]*"|[A-Za-z_]+', line):
                section = section.setdefault(key.strip('"'), {})
        else:
            key, value = line.split("=", 1)
            section[key.strip()] = json.loads(value)
    return config


def layer(name, config):
    version = hashlib.sha256(json.dumps(config, sort_keys=True).encode()).hexdigest()
    return {"name": name, "config": config, "version": f"sha256:{version}"}


def git(cwd, *args):
    return Path(subprocess.check_output(["git", "-C", cwd, *args], text=True).rstrip("\n"))


def read(cwd):
    root = git(cwd, "rev-parse", "--show-toplevel")
    main = git(cwd, "rev-parse", "--path-format=absolute", "--git-common-dir").parent
    user_path = Path(os.environ["CODEX_HOME"]) / "config.toml"
    user = read_toml(user_path)
    projects = user.get("projects", {})
    trust = projects.get(str(root), projects.get(str(main), {})).get("trust_level")
    layers = [layer({"type": "user", "file": str(user_path), "profile": None}, user)]
    for directory in reversed((cwd, *cwd.parents)):
        dot_codex = directory / ".codex"
        if not directory.is_relative_to(root) or not dot_codex.is_dir():
            continue
        project = layer({"type": "project", "dotCodexFolder": str(dot_codex)},
                        read_toml(dot_codex / "config.toml"))
        if trust != "trusted":
            project["disabledReason"] = "Inactive project layer"
        layers.append(project)

    servers, origins = {}, {}
    for entry in layers:
        if "disabledReason" in entry:
            continue
        for name, config in entry["config"].get("mcp_servers", {}).items():
            servers.setdefault(name, {"enabled": True}).update(config)
            for key, value in config.items():
                fields = [f"{key}.{i}" for i in range(len(value))] if isinstance(value, list) else [key]
                for field in fields:
                    origins[f"mcp_servers.{name}.{field}"] = {
                        attr: entry[attr] for attr in ("name", "version")
                    }
    return {"config": {"mcp_servers": servers}, "origins": origins, "layers": layers[::-1]}


for line in sys.stdin:
    request = json.loads(line)
    if "id" not in request:
        continue
    method = request["method"]
    if method == "initialize":
        result = {"userAgent": "codex/0.172.0-fixture"}
    else:
        assert method == "config/read", method
        assert request["params"]["includeLayers"]
        result = read(Path(request["params"]["cwd"]))
    print(json.dumps({"id": request["id"], "result": result}), flush=True)
