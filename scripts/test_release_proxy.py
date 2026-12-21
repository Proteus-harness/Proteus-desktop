"""Exercise proxy propagation through the real portable launcher and release gate."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import call, patch

if __package__:
    from ._fixture_source import load_file
else:
    from _fixture_source import load_file

ASSETS = Path(__file__).resolve().parent / "portable"
proxy = load_file("system_proxy", ASSETS / "system_proxy.py")


class PortableProxyTests(unittest.TestCase):
    def settings(self, values):
        return patch.object(proxy, "setting", side_effect=lambda schema, key: values.get((schema, key)))

    def test_manual_proxy_auth_ipv6_and_loopback_bypass(self):
        values = {(proxy.SCHEMA, "mode"): "manual", (proxy.SCHEMA, "use-same-proxy"): True,
                  (proxy.SCHEMA, "ignore-hosts"): ["*.example.invalid", "localhost,::1"],
                  (proxy.SCHEMA + ".http", "host"): "::1", (proxy.SCHEMA + ".http", "port"): 10808,
                  (proxy.SCHEMA + ".http", "use-authentication"): True,
                  (proxy.SCHEMA + ".http", "authentication-user"): "user@name",
                  (proxy.SCHEMA + ".http", "authentication-password"): "a:/ b"}
        with self.settings(values):
            env = proxy.environment({})
        for name in ("HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY"):
            self.assertEqual(env[name], "http://user%40name:a%3A%2F%20b@[::1]:10808")
        self.assertEqual(set(env["NO_PROXY"].split(",")),
                         {".example.invalid", "localhost", "127.0.0.1", "::1"})

    def test_separate_https_and_http_fallback(self):
        values = {(proxy.SCHEMA, "mode"): "manual", (proxy.SCHEMA, "use-same-proxy"): False}
        for kind, host, port in [("http", "http.invalid", 8080), ("https", "tls.invalid", 8443)]:
            values[(proxy.SCHEMA + "." + kind, "host")] = host
            values[(proxy.SCHEMA + "." + kind, "port")] = port
        with self.settings(values):
            env = proxy.environment({})
            self.assertEqual(env["HTTPS_PROXY"], "http://tls.invalid:8443")
            self.assertNotIn("ALL_PROXY", env)
            values[(proxy.SCHEMA + ".https", "port")] = 0
            self.assertEqual(proxy.environment({})["HTTPS_PROXY"], "http://http.invalid:8080")

    def test_absent_hosts_do_not_query_unused_ports(self):
        http = proxy.SCHEMA + ".http"
        https = proxy.SCHEMA + ".https"
        for host, expected in [("http.invalid", "http://http.invalid:8080"), ("", None)]:
            with self.subTest(host=host):
                values = {(proxy.SCHEMA, "mode"): "manual",
                          (proxy.SCHEMA, "use-same-proxy"): False,
                          (http, "host"): host, (http, "port"): 8080}
                with self.settings(values) as settings:
                    env = proxy.environment({})
                self.assertEqual(env.get("HTTPS_PROXY"), expected)
                self.assertNotIn(call(https, "port"), settings.call_args_list)
                self.assertEqual(call(http, "port") in settings.call_args_list, bool(host))
                self.assertEqual(call(http, "use-authentication") in settings.call_args_list, bool(host))

    def test_explicit_environment_takes_precedence(self):
        with patch.object(proxy, "setting") as setting:
            env = proxy.environment({"https_proxy": "http://explicit.invalid:8080", "NO_PROXY": "internal.invalid"})
        setting.assert_not_called()
        self.assertEqual(env["https_proxy"], "http://explicit.invalid:8080")
        self.assertNotIn("HTTP_PROXY", env)
        self.assertIn("internal.invalid", env["NO_PROXY"])
        self.assertIn("127.0.0.1", env["no_proxy"])

    def test_explicit_no_proxy_wildcard_remains_global(self):
        from urllib.request import proxy_bypass_environment

        for overrides, expected in [
            ({"NO_PROXY": "*"}, True),
            ({"NO_PROXY": "internal.invalid", "no_proxy": "*"}, True),
            ({"NO_PROXY": "*", "no_proxy": "internal.invalid"}, False),
            ({"NO_PROXY": "*", "no_proxy": ""}, False),
            ({"NO_PROXY": "*,internal.invalid"}, False),
        ]:
            with self.subTest(overrides=overrides), patch.object(proxy, "setting") as setting:
                env = proxy.environment({"HTTPS_PROXY": "http://explicit.invalid:8080", **overrides})
                setting.assert_not_called()
                value = env["no_proxy"]
                self.assertEqual(value, env["NO_PROXY"])
                self.assertEqual(value == "*", expected)
                self.assertEqual(proxy_bypass_environment("origin.invalid", {"no": value}), expected)
                self.assertTrue(proxy_bypass_environment("127.0.0.1", {"no": value}))

    def test_disabled_or_unavailable_settings_do_not_enable_saved_proxy(self):
        for mode in ("none", "auto", None):
            with self.settings({(proxy.SCHEMA, "mode"): mode,
                                (proxy.SCHEMA + ".http", "host"): "saved.invalid",
                                (proxy.SCHEMA + ".http", "port"): 8080}):
                env = proxy.environment({})
            self.assertFalse(any(key.lower() in proxy.PROXIES for key in env))

    def test_native_version_does_not_source_user_config_or_seed_profiles(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            portable = root / "portable"
            launch = portable / "proteus-native"
            binary = portable / "bin/proteus-native"
            binary.parent.mkdir(parents=True)
            shutil.copy2(ASSETS / "proteus-native", launch)
            binary.write_text('#!/bin/sh\nprintf "%s\\n" "${LD_LIBRARY_PATH-}" "$@"\n')
            binary.chmod(0o755)
            config = root / "client settings"
            config.mkdir()
            (config / "environment").write_text('printf tried > "$FIXTURE_ENV_MARK"\nexit 27\n')
            mark = root / "sourced"
            loader = str(root / "inherited library path")
            env = {**os.environ, "PROTEUS_CONFIG_HOME": str(config), "FIXTURE_ENV_MARK": str(mark),
                   "LD_LIBRARY_PATH": loader}
            for flag in ("--version", "-V"):
                result = subprocess.run([str(launch), flag], env=env, cwd=root, text=True,
                                        capture_output=True, timeout=5)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(result.stdout.splitlines(), [loader, flag])
                self.assertFalse(mark.exists())
                self.assertFalse((config / "configs").exists())
            fresh = root / "fresh config"
            result = subprocess.run([str(launch), "--version"], env={**env, "PROTEUS_CONFIG_HOME": str(fresh)},
                                    cwd=root, capture_output=True, timeout=5)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertFalse(fresh.exists())
            result = subprocess.run([str(launch), "--version", "extra"], env=env, cwd=root,
                                    capture_output=True, timeout=5)
            self.assertEqual(result.returncode, 27)
            self.assertEqual(mark.read_text(), "tried")

    def test_launch_does_not_replace_a_profile_created_during_seed(self):
        with tempfile.TemporaryDirectory() as work:
            base = Path(work)
            share, configs = base / "share", base / "user/configs"
            bundled = share / "configs"
            bundled.mkdir(parents=True)
            shutil.copy2(ASSETS.parent / "install.py", share)
            (bundled / "config.toml").write_text("stock")
            (bundled / ".stock-tool-policies-v3").touch()

            def concurrent(path, dest):
                self.assertEqual(Path(path).read_text(), "stock")
                self.assertFalse(dest.exists())
                dest.write_text("custom")
                raise FileExistsError

            with patch.object(os, "link", side_effect=concurrent) as link:
                proxy.seed_profiles(share, configs)
                link.assert_called_once()
            self.assertEqual(list(configs.iterdir()), [configs / "config.toml"])
            self.assertEqual((configs / "config.toml").read_text(), "custom")
            # The complete launch path must not import the installer a second time.
            with patch("runpy.run_path", side_effect=AssertionError):
                proxy.seed_profiles(share, configs)

    @unittest.skipUnless(sys.platform == "linux", "Linux package")
    def test_seeding_without_hard_links_never_replaces_a_concurrent_profile(self):
        import ctypes
        import errno
        if not hasattr(ctypes.CDLL(None), "renameat2"):
            self.skipTest("libc without renameat2")
        with tempfile.TemporaryDirectory() as work:
            base = Path(work)
            share, configs = base / "share", base / "user/configs"
            (share / "configs").mkdir(parents=True)
            shutil.copy2(ASSETS.parent / "install.py", share)
            for name in ("new", "custom"):
                (share / "configs" / name).write_text("stock")

            def unavailable(path, dest):
                if dest.name == "custom":
                    dest.write_text("custom")
                raise OSError(errno.EOPNOTSUPP, "no hard links")

            with patch.object(os, "link", side_effect=unavailable):
                proxy.seed_profiles(share, configs)
            self.assertEqual({f.name: f.read_text() for f in configs.iterdir()},
                             {"new": "stock", "custom": "custom"})

    def test_launcher_forwards_arguments_and_config_environment_to_child(self):
        with tempfile.TemporaryDirectory(prefix="proteus-launcher-test-") as temporary:
            root = Path(temporary)
            portable, config = root / "Portable with spaces", root / "config"
            for relative in ("bin", "share/configs"):
                (portable / relative).mkdir(parents=True)
            (portable / "share/configs/config.toml").write_text("# synthetic launcher profile\n")
            config.mkdir()
            for relative in ("proteus-native", "system_proxy.py"):
                target = portable / ("share" if relative.endswith(".py") else "") / relative
                shutil.copy2(ASSETS / relative, target)
            shutil.copy2(ASSETS.parent / "settings-migration.py", portable / "share")
            shutil.copy2(ASSETS.parent / "install.py", portable / "share")
            binary = portable / "bin/proteus-native"
            binary.write_text(f"#!{sys.executable}\nimport json,os,sys\n"
                              "print(json.dumps({'args':sys.argv[1:],'proxy':os.environ.get('HTTPS_PROXY'),"
                              "'bypass':os.environ['NO_PROXY'],'server':os.environ['PROTEUS_BIN'],"
                              "'config':os.environ['PROTEUS_CONFIG_HOME'],"
                              "'second_env':os.environ.get('TEST_SECOND_ENV_SOURCED'),"
                              "'codex':os.environ.get('PROTEUS_CODEX_EXECUTABLE')}))\n")
            binary.chmod(0o755)
            codex = root / "synthetic home/.npm-global/bin/codex"
            codex.parent.mkdir(parents=True)
            codex.write_text("#!/bin/sh\nexit 0\n")
            codex.chmod(0o755)
            (config / "environment").write_text("export HTTPS_PROXY='http://configured.invalid:8080'\n")
            env = {key: value for key, value in os.environ.items()
                   if key.lower() not in (*proxy.PROXIES, "no_proxy")}
            env["PROTEUS_CONFIG_HOME"] = str(config)
            env["HOME"] = str(root / "synthetic home")
            tools = root / "launcher tools"
            tools.mkdir()
            for name in ("dirname", "readlink", "python3"):
                (tools / name).symlink_to(sys.executable if name == "python3" else shutil.which(name))
            env["PATH"] = str(tools)
            for key in ("PROTEUS_CODEX_EXECUTABLE", "npm_config_prefix", "NPM_CONFIG_PREFIX"):
                env.pop(key, None)
            args = ["--choose-workspace", "папка с пробелами", "literal;$(value)"]
            result = subprocess.run([portable / "proteus-native", *args], cwd=root,
                                    env=env, capture_output=True, text=True, check=True, timeout=10)
            output = json.loads(result.stdout)
            self.assertEqual(output["args"], args)
            self.assertEqual(output["proxy"], "http://configured.invalid:8080")
            self.assertIn("127.0.0.1", output["bypass"])
            self.assertEqual(output["server"], str(portable / "bin/proteus"))
            self.assertIsNone(output["codex"])
            # The same launcher must use current desktop settings on every launch.
            (config / "environment").unlink()
            settings = root / "settings.txt"
            fake = portable / "bin/gsettings"
            fake.write_text("""#!/bin/sh
if [ "$#" -eq 3 ]; then
    while IFS='|' read -r schema key value; do
        if [ "$schema" = "$2" ] && [ "$key" = "$3" ]; then
            printf '%s\\n' "$value"
            exit
        fi
    done < "$TEST_PROXY_SETTINGS" || exit 1
fi
printf '%s\\n' None
""")
            fake.chmod(0o755)
            env["TEST_PROXY_SETTINGS"] = str(settings)
            env["PATH"] = str(portable / "bin") + os.pathsep + env["PATH"]
            for mode, port in [("manual", 10808), ("none", 10808), ("manual", 10809)]:
                settings.write_text(
                    f"{proxy.SCHEMA}|mode|{mode!r}\n"
                    f"{proxy.SCHEMA}|use-same-proxy|true\n"
                    f"{proxy.SCHEMA}|ignore-hosts|@as []\n"
                    f"{proxy.SCHEMA}.http|host|'127.0.0.1'\n"
                    f"{proxy.SCHEMA}.http|port|{port}\n"
                )
                result = subprocess.run([portable / "proteus-native", *args], cwd=root,
                                        env=env, capture_output=True, text=True, check=True, timeout=10)
                output = json.loads(result.stdout)
                expected = f"http://127.0.0.1:{port}" if mode == "manual" else None
                self.assertEqual(output["proxy"], expected)
                self.assertEqual(output["args"], args)
                self.assertIsNone(output["codex"])
            (config / "environment").write_text("export PROTEUS_CODEX_EXECUTABLE='/missing/explicit codex'\n")
            result = subprocess.run([portable / "proteus-native"], cwd=root, env=env,
                                    capture_output=True, text=True, check=True, timeout=10)
            self.assertEqual(json.loads(result.stdout)["codex"], "/missing/explicit codex")

            # An override must not upgrade the root that supplied it. No
            # arguments exercise default-profile migration.
            original = config / "configs/config.toml"
            # The no-argument invocation above has already upgraded this profile.
            # Restore a legacy profile to detect migration of the wrong root.
            original.write_bytes(b"# synthetic legacy profile\n")
            before = original.read_bytes()
            self.assertNotIn(b"session_storage", before)
            redirected = root / "redirected config"
            redirected.mkdir()
            (redirected / "environment").write_text("export TEST_SECOND_ENV_SOURCED=yes\n")
            env.pop("TEST_SECOND_ENV_SOURCED", None)
            env.pop("PROTEUS_CONFIG_PATH", None)
            env["XDG_STATE_HOME"] = str(root / "migration state")
            env["TEST_EFFECTIVE_CONFIG"] = str(redirected)
            (config / "environment").write_text(
                'export PROTEUS_CONFIG_HOME="$TEST_EFFECTIVE_CONFIG"\n')
            result = subprocess.run([portable / "proteus-native"], cwd=root,
                                    env=env, capture_output=True, text=True, check=True, timeout=10)
            redirected_launch = json.loads(result.stdout)
            self.assertEqual(redirected_launch["config"], str(redirected))
            self.assertIsNone(redirected_launch["second_env"])
            self.assertEqual(original.read_bytes(), before)
            default = (redirected / "configs/config.toml").read_text()
            self.assertIn('session_storage = "conversation"', default)


if __name__ == "__main__":
    unittest.main()
