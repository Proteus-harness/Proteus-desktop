"""Prepare the default profile and proxy settings for a portable launch."""
import ast
import os
import subprocess
import sys
from urllib.parse import quote

SCHEMA = "org.gnome.system.proxy"
PROXIES = ("http_proxy", "https_proxy", "all_proxy")


def setting(schema, key):
    try:
        result = subprocess.run(["gsettings", "get", schema, key],
                                capture_output=True, text=True, timeout=2, check=True)
        value = result.stdout.strip().removeprefix("@as ")
        if value in ("true", "false"):
            return value == "true"
        return ast.literal_eval(value)
    except (OSError, subprocess.SubprocessError, ValueError, SyntaxError):
        return None


def endpoint(kind):
    schema = SCHEMA + "." + kind
    host = setting(schema, "host")
    if not host:
        return None
    port = setting(schema, "port")
    if not isinstance(port, int) or not 0 < port <= 65535:
        return None
    if ":" in host and not host.startswith("["):
        host = "[" + host + "]"
    authority = f"{host}:{port}"
    if kind == "http" and setting(schema, "use-authentication"):
        user = quote(setting(schema, "authentication-user") or "", safe="")
        password = quote(setting(schema, "authentication-password") or "", safe="")
        authority = f"{user}:{password}@{authority}"
    return "http://" + authority


def environment(inherited):
    result = dict(inherited)
    explicit = any(result.get(key) or result.get(key.upper()) for key in PROXIES)
    ignored = []
    if not explicit and setting(SCHEMA, "mode") == "manual":
        http = endpoint("http")
        same = setting(SCHEMA, "use-same-proxy")
        https = http if same and http else endpoint("https") or http
        fallback = http if same and http else None
        for name, value in zip(PROXIES, (http, https, fallback)):
            if value:
                result[name] = result[name.upper()] = value
        ignored = setting(SCHEMA, "ignore-hosts") or []
    # The owned app-server and stdio processes must still reach loopback directly.
    bypass = [result.get("no_proxy", ""), result.get("NO_PROXY", ""), *ignored,
              "localhost", "127.0.0.1", "::1"]
    hosts = dict.fromkeys(host.strip().removeprefix("*")
                          for group in bypass for host in group.split(",") if host.strip())
    result["no_proxy"] = result["NO_PROXY"] = ",".join(hosts)
    return result


def upgrade_startup(profile):
    from contextlib import redirect_stdout
    from pathlib import Path
    import runpy

    try:
        helper = Path(__file__).with_name("settings-migration.py")
        with open(os.devnull, "w") as output, redirect_stdout(output):
            runpy.run_path(str(helper))["main"](["upgrade-startup", profile])
    except SystemExit:
        # Validation errors are already on stderr. The backend can still start.
        pass
    except Exception:
        import traceback
        traceback.print_exc()


if __name__ == "__main__":
    command = sys.argv[1:]
    if command[0] == "--upgrade-startup":
        upgrade_startup(command[1])
        command = command[2:]
    os.execvpe(command[0], command, environment(os.environ))
