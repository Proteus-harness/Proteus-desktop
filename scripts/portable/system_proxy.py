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
    # An explicit '*' already includes loopback and must stay a standalone value.
    explicit_bypass = result.get("no_proxy", result.get("NO_PROXY", ""))
    if explicit_bypass.strip() == "*":
        result["no_proxy"] = result["NO_PROXY"] = "*"
        return result
    # The owned app-server and stdio processes must still reach loopback directly.
    bypass = [result.get("no_proxy", ""), result.get("NO_PROXY", ""), *ignored,
              "localhost", "127.0.0.1", "::1"]
    hosts = dict.fromkeys(host.strip().removeprefix("*")
                          for group in bypass for host in group.split(",") if host.strip())
    result["no_proxy"] = result["NO_PROXY"] = ",".join(hosts)
    return result


def needs_stock_upgrade(share, configs):
    if not (configs / ".stock-tool-policies-v3").exists():
        return True
    idle = not (configs / ".stock-model-idle-v1").exists()
    warm = not (configs / ".stock-model-warm-v1").exists()
    if not idle and not warm:
        return False
    # Avoid loading the migration helper on every launch with older bundles.
    try:
        default = (share / "configs/config.toml").read_bytes()
        return ((idle and b"http_model_idle_ms" in default)
                or (warm and b"http_model_warm_limit" in default))
    except OSError:
        return False


def upgrade_profiles(steps):
    from contextlib import redirect_stdout
    from pathlib import Path
    import runpy

    # Reuse the interpreter and helper, not validation results or transactions.
    # A failed stock sweep must not suppress repair of the default profile.
    migrate = None
    for arguments in steps:
        try:
            with open(os.devnull, "w") as output, redirect_stdout(output):
                if migrate is None:
                    helper = Path(__file__).with_name("settings-migration.py")
                    migrate = runpy.run_path(str(helper))["main"]
                migrate(arguments)
        except SystemExit:
            # Validation errors are already on stderr. The backend can still start.
            pass
        except Exception:
            import traceback
            traceback.print_exc()


def seed_profiles(share, configs):
    """Keep launcher selection rules without a second writer or one cp process per folder."""
    source = share / "configs"
    root = source.resolve()
    publish = None

    def seed(folder, target):
        nonlocal publish
        if target.is_dir() and target.samefile(folder):
            return
        if target.resolve().is_relative_to(root):
            raise SystemExit(f"Cannot seed profiles inside the bundled configs: {target}")
        if not target.is_dir():
            target.mkdir(parents=True, exist_ok=True)
        found = False
        # Use bundled directory-entry types rather than calling stat on every
        # source on warm launches. Close each directory before descending.
        with os.scandir(folder) as listing:
            entries = list(listing)
        for item in entries:
            # Match the shell glob: no root dotfiles, especially migration markers.
            if folder == source and item.name.startswith("."):
                continue
            found = True
            # The old top-level basename command trimmed any trailing newlines.
            name = item.name.rstrip("\n") if folder == source else item.name
            dest = target / name
            if item.is_dir(follow_symlinks=False):
                seed(folder / item.name, dest)
            elif not os.path.lexists(dest) and item.is_file():
                if publish is None:
                    import runpy
                    publish = runpy.run_path(str(share / "install.py"))["publish_profile"]
                publish(folder / item.name, dest)

        if folder == source and not found:
            raise SystemExit(f"No bundled profiles at {folder}")

    seed(source, configs)


if __name__ == "__main__":
    from pathlib import Path

    command = sys.argv[1:]
    steps = []
    if command[0] == "--seed-profiles":
        share = Path(__file__).parent
        config_home, command = command[1], command[2:]
        if not config_home or config_home.startswith("-"):
            raise SystemExit(f"Invalid profile directory: {config_home!r}; use an explicit path")
        configs = Path(config_home) / "configs"
        seed_profiles(share, configs)
        if needs_stock_upgrade(share, configs) and not configs.samefile(share / "configs"):
            steps.append(["upgrade-stock-tool-policies", "--agent-config", config_home])
    if command[0] == "--upgrade-startup":
        steps.append(["upgrade-startup", command[1]])
        command = command[2:]
    if steps:
        upgrade_profiles(steps)
    os.execvpe(command[0], command, environment(os.environ))
