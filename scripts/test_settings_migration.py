"""Settings transfer must survive home changes without exporting account state."""
from contextlib import contextmanager
import errno
from functools import cache
from hashlib import sha256
import io
import json
import os
import runpy
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile
import tomllib
import unittest
from types import SimpleNamespace
from unittest.mock import patch

SCRIPT = Path(__file__).with_name('settings-migration.py')


@cache
def migration_helpers():
    """Load the same helpers once; CLI and launcher tests still start fresh processes."""
    return runpy.run_path(str(SCRIPT))


class SettingsMigrationTests(unittest.TestCase):
    def test_idle_worker_upgrade_preserves_custom_launches_and_explicit_choices(self):
        upgrade = migration_helpers()['with_stock_policies']
        source = (b'[components.files]\r\ncommand = "files"\r\n'
                  b'[components.files.exports.tool.read]\r\n'
                  b'[components.patch]\r\ncommand = "my-wrapper"\r\n'
                  b'[components.patch.exports.tool.apply]\r\n')
        stock = self.root / 'stock.toml'
        stock.write_bytes(source.replace(b'command = "my-wrapper"', b'command = "patch"')
                          .replace(b'command = ', b'release_when_idle = true\r\ncommand = ')
                          + b'[components.files.exports.tool.write]\r\n')
        expected = source.replace(b'[components.files]\r\n', b'[components.files]\r\nrelease_when_idle = true\r\n')
        self.assertEqual(upgrade(source, stock), expected)
        self.assertEqual(upgrade(expected, stock), expected)
        for custom in (expected.replace(b'= true', b'= false'),
                       source.replace(b'tool.read', b'tool.custom'),
                       b'include = "parent.toml"\n' + source):
            self.assertEqual(upgrade(custom, stock), custom)

    def test_discovery_upgrade_handles_profiles_with_existing_idle_rules(self):
        upgrade = migration_helpers()['with_stock_policies']
        idle = b'[components.files]\nrelease_when_idle = true\ncommand = "files"\n[components.files.exports.tool.read]\n'
        shell = b'[components.shell]\ncommand = "shell"\n[components.shell.exports.tool.exec]\n'
        stock = self.root / 'stock.toml'
        updated = shell.replace(b'command =', b'release_after_discovery = true\ncommand =')
        stock.write_bytes(idle + updated)
        self.assertEqual(upgrade(idle + shell, stock), idle + updated)
        for custom in (updated.replace(b'= true', b'= false'), shell.replace(b'"shell"', b'"wrapper"')):
            self.assertEqual(upgrade(idle + custom, stock), idle + custom)

    def test_hook_upgrade_keeps_replacements_and_explicit_subscriptions(self):
        upgrade = migration_helpers()['with_stock_policies']
        old = (b'[modules]\r\nhooks = ["compact"]\r\n[components.prepare]\r\n'
               b'command = "prepare"\r\n[components.prepare.exports.hook.compact]\r\n')
        stock = self.root / 'stock.toml'
        stock.write_bytes(old.replace(b'[modules]\r\n',
                                      b'[modules]\r\nhook_events.compact = ["before_context"]\r\n'))
        result = upgrade(old, stock)
        self.assertEqual(tomllib.loads(result.decode()), tomllib.loads(stock.read_text()))
        self.assertNotIn(b'\n', result.replace(b'\r\n', b''))
        for custom in (result, old.replace(b'"prepare"', b'"wrapper"'), b'include = "parent"\n' + old):
            self.assertEqual(upgrade(custom, stock), custom)

    def test_stock_worker_with_older_exports_subscribes_only_its_selected_hook(self):
        upgrade = migration_helpers()['with_stock_policies']
        profile = (b'[modules]\nhooks = ["codex_compact"]\n'
                   b'[components.compactor]\ncommand = "prepare"\n'
                   b'[components.compactor.exports.hook.codex_compact]\n')
        stock = self.root / 'stock.toml'
        stock.write_bytes(profile.replace(
            b'hooks = ["codex_compact"]',
            b'hooks = ["codex_compact", "base"]\nhook_events.codex_compact = ["before_context"]\n'
            b'hook_events.base = ["before_model"]',
        ) + b'[components.compactor.exports.hook.base]\n')
        result = upgrade(profile, stock)
        self.assertEqual(tomllib.loads(result.decode())['modules'],
                         {'hooks': ['codex_compact'], 'hook_events': {'codex_compact': ['before_context']}})
        self.assertEqual(upgrade(result, stock), result)
        for custom in (profile + b'alias = "other"\n', profile + b'[components.compactor.exports.tool.extra]\n',
                       profile.replace(b'"prepare"', b'"my-worker"'), profile.replace(b'command =', b'args = ["custom"]\ncommand =')):
            self.assertEqual(upgrade(custom, stock), custom)

    def test_tuned_stock_hook_profiles_update_root_and_inline_roles(self):
        upgrade = migration_helpers()['with_stock_hook_events']
        source = (b'[modules]\nhooks = ["compact"]\n[components.prepare]\ncommand = "prepare"\n'
                  b'[components.prepare.exports.hook.compact]\n')
        role = (b'[[agent_control.roles]]\nname = "helper"\n'
                + source.replace(b'[modules]', b'[agent_control.roles.config.modules]')
                        .replace(b'[components.', b'[agent_control.roles.config.components.'))
        stock = self.root / 'stock.toml'
        expected = (source + role).replace(b'hooks = ["compact"]\n',
                                          b'hooks = ["compact"]\nhook_events.compact = ["before_context"]\n')
        stock.write_bytes(expected.replace(b'command = "prepare"\n',
                                           b'command = "prepare"\nrelease_when_idle = true\n'
                                           b'transport.max_frame_bytes = 1024\n'))
        tuned = (role + source).replace(b'command = "prepare"\n',
                                       b'command = "prepare"\ntransport.max_frame_bytes = 4096\n')
        upgraded = upgrade(tuned, stock)
        expected_profile = tomllib.loads(expected.decode())
        for profile in (expected_profile, expected_profile['agent_control']['roles'][0]['config']):
            profile['components']['prepare']['transport'] = {'max_frame_bytes': 4096}
        self.assertEqual(tomllib.loads(upgraded.decode()), expected_profile)
        self.assertEqual(upgrade(upgraded, stock), upgraded)

    def test_context_prompt_upgrade_is_exact_scoped_and_idempotent(self):
        upgrade = migration_helpers()['with_stock_context_prompt']
        old = 'You manage your working context.\nKeep $PROTEUS_MEMORY.\n'
        new = 'No schedule. Keep $PROTEUS_MEMORY.\n'
        stock = self.root / 'stock.toml'

        def profile(root, editor, hooks='working_context'):
            return (f'# local settings\n[[instructions]]\nkind = "System"\npriority = 100\n'
                    f'text = """\n{root}"""\n[modules]\nhooks = ["{hooks}"]\n'
                    f'[[agent_control.roles]]\nname = "editor"\n'
                    f'[agent_control.roles.config.modules]\nhooks = ["working_context"]\n'
                    f'[[agent_control.roles.config.instructions]]\nkind = "System"\n'
                    f'priority = 100\ntext = {json.dumps(editor)} # note\n'
                    f'[[agent_control.roles.config.instructions]]\nkind = "System"\n'
                    f'priority = 110\ntext = "unchanged"\n').replace('\n', '\r\n').encode()

        stock.write_bytes(profile(new, new))
        with patch.dict(upgrade.__globals__, PREVIOUS_CONTEXT_PROMPTS={sha256(old.encode()).hexdigest()}):
            for custom in (old + ' ', old + 'extra instructions', 'custom'):
                self.assertEqual(upgrade(profile(custom, old), stock), profile(custom, new))
                self.assertEqual(upgrade(profile(old, custom), stock), profile(new, custom))
            before = profile(old, old)
            self.assertEqual(upgrade(before, stock), profile(new, new))
            self.assertEqual(upgrade(profile(new, new), stock), profile(new, new))
            self.assertEqual(upgrade(profile(old, old, 'other'), stock), profile(old, new, 'other'))
            for source in (b'include = "parent.toml"\n' + before,
                           before.replace(b'priority = 100', b'priority = 99'),
                           before.replace(b'"unchanged"', json.dumps(old).encode())):
                self.assertEqual(upgrade(source, stock), source)

    def test_stock_policies_reuse_only_the_last_accepted_profile(self):
        upgrade = migration_helpers()['with_stock_policies']
        profile = (b'[modules]\nhooks = ["compact"]\n[components.prepare]\n'
                   b'command = "prepare"\n[components.prepare.exports.hook.compact]\n')
        stock = self.root / 'stock.toml'
        idle = profile.replace(b'command =', b'release_when_idle = true\ncommand =')
        expected = idle.replace(b'hooks =', b'hook_events."compact" = ["before_context"]\nhooks =')
        stock.write_bytes(expected)
        with patch.object(tomllib, 'loads', wraps=tomllib.loads) as parse:
            self.assertEqual(upgrade(profile, stock), expected)
        self.assertEqual([call.args[0] for call in parse.call_args_list],
                         [data.decode() for data in (profile, idle, expected)])
        # If the first header cannot be rewritten, the remaining worker
        # must still receive its own flag. The hook must stay unchanged.
        custom = profile.replace(b'[components.prepare]', b'[components.prepare] # local')
        other = b'[components.read]\ncommand = "read"\n[components.read.exports.tool.read]\n'
        marked = other.replace(b'command =', b'release_after_discovery = true\ncommand =')
        stock.write_bytes(expected + marked)
        self.assertEqual(upgrade(custom + other, stock), custom + marked)
        # If both use the same flag, reject a partial rewrite of that step.
        stock.write_bytes(expected + marked.replace(b'release_after_discovery', b'release_when_idle'))
        self.assertEqual(upgrade(custom + other, stock), custom + other)

    def test_tool_policy_refresh_identifies_pristine_named_profiles_and_fragments(self):
        changes = migration_helpers()['stock_tool_policy_updates']
        installed = self.root / 'installed'
        bundled = self.root / 'bundle'
        for directory in (installed, bundled):
            (directory / 'fragments').mkdir(parents=True)
        before = b'[components.shell]\ncommand = "shell"\n'
        after = before.replace(b'command =', b'release_after_discovery = true\ncommand =')
        custom = installed / 'custom.toml'
        old = installed / 'fragments/preset.toml'
        for relative in ('custom.toml', 'fragments/preset.toml'):
            (bundled / relative).write_bytes(after)
        custom.write_bytes(before.replace(b'"shell"', b'"other"'))
        old.write_bytes(before)
        self.assertEqual(changes(installed, bundled), {old: after})
        old.write_bytes(after)
        self.assertEqual(changes(installed, bundled), {})
        old.write_bytes(b'schema_version = 2\n' + before)
        (bundled / 'fragments/preset.toml').write_bytes(b'schema_version = 2\n' + after)
        with self.assertRaisesRegex(ValueError, 'schema_version'):
            changes(installed, bundled)

    def test_working_context_subscriptions_only_fill_an_unmodified_profile(self):
        changes = migration_helpers()['stock_tool_policy_updates']
        installed = self.root / 'old'
        bundled = self.root / 'new'
        installed.mkdir()
        bundled.mkdir()
        before = b'[modules]\nhooks = ["working_context"]\n'
        after = before + b'hook_events.working_context = ["before_context", "before_model"]\n'
        (bundled / 'config.toml').write_bytes(after)
        target = installed / 'config.toml'
        target.write_bytes(before)
        self.assertEqual(changes(installed, bundled), {target: after})
        target.write_bytes(before.replace(b'working_context', b'codex_compact'))
        self.assertEqual(changes(installed, bundled), {})

    def test_stock_tool_policy_marker_waits_for_the_new_bundled_policies(self):
        portable = self.root / 'portable'
        launcher = portable / 'proteus-native'
        share = portable / 'share'
        bundled = share / 'configs'
        (bundled / 'fragments').mkdir(parents=True)
        launcher.write_bytes((SCRIPT.parent / 'portable/proteus-native').read_bytes())
        (share / SCRIPT.name).write_bytes(SCRIPT.read_bytes())
        (share / 'install.py').write_bytes((SCRIPT.parent / 'install.py').read_bytes())
        (share / 'system_proxy.py').write_bytes((SCRIPT.parent / 'portable/system_proxy.py').read_bytes())
        native = portable / 'bin/proteus-native'
        native.parent.mkdir()
        native.write_text('#!/bin/sh\necho "fixture launcher continued"\n')
        native.chmod(0o755)
        installed = self.agent / 'configs'
        (installed / 'fragments').mkdir()
        legacy_marker = installed / '.stock-tool-policies-v1'
        marker = installed / '.stock-tool-policies-v3'

        before = (b'[modules]\nhooks = ["codex_compact"]\n'
                  b'[components.shell]\ncommand = "shell"\n')
        workers = before.replace(b'command =', b'release_after_discovery = true\ncommand =')
        after = workers.replace(b'[modules]\n',
                                b'[modules]\nhook_events.codex_compact = ["before_context"]\n')
        named = Path('codex.config.toml')
        fragment = Path('fragments/shared.toml')
        custom = Path('custom.config.toml')
        opted_out = Path('opted-out.config.toml')
        custom_bytes = before.replace(b'"shell"', b'"my-shell"')
        opted_out_bytes = workers.replace(b'release_after_discovery = true',
                                          b'release_after_discovery = false')
        for path in (named, fragment, custom):
            (installed / path).write_bytes(custom_bytes if path == custom else before)

        def upgrade(*args):
            result = subprocess.run(
                ['sh', str(launcher), *args],
                env={'PATH': os.environ['PATH'], 'HOME': str(self.source),
                     'PROTEUS_CONFIG_HOME': str(self.agent),
                     'https_proxy': 'http://offline.invalid',
                     'XDG_STATE_HOME': str(self.root / 'state')},
                check=True, capture_output=True, text=True,
            )
            self.assertEqual(result.stdout.strip(), 'fixture launcher continued')
            return result

        for template in (before, workers):
            (bundled / 'config.toml').write_bytes(template)
            for path in (named, fragment, custom):
                (bundled / path).write_bytes(template)
            upgrade('--explicit-profile-fixture')
            self.assertFalse(legacy_marker.exists())
            self.assertFalse(marker.exists())
            for path in (named, fragment):
                self.assertEqual((installed / path).read_bytes(), before)

        # The old launcher could refresh a profile from a partially updated bundle.
        legacy_marker.touch()
        (installed / '.stock-tool-policies-v2').touch()
        (installed / named).write_bytes(workers)
        (installed / fragment).write_bytes(after.replace(b'release_after_discovery = true\n', b''))
        (installed / opted_out).write_bytes(opted_out_bytes)
        for path in (Path('config.toml'), named, fragment, custom, opted_out):
            (bundled / path).write_bytes(after)
        # The stock-policy migration operates on a whole config root, unlike
        # upgrade-startup/upgrade-storage which can take a single profile.
        old_named, old_fragment = (installed / named).read_bytes(), (installed / fragment).read_bytes()
        for flags in ([], ['--dry-run']):
            result = subprocess.run(
                [sys.executable, str(share / SCRIPT.name), 'upgrade-stock-tool-policies',
                 str(installed / named), '--home', str(self.source), *flags],
                capture_output=True, text=True,
            )
            self.assertEqual(result.returncode, 2, result.stderr)
            self.assertIn('does not accept a profile', result.stderr)
            self.assertFalse(marker.exists())
            self.assertEqual((installed / named).read_bytes(), old_named)
            self.assertEqual((installed / fragment).read_bytes(), old_fragment)
            self.assertFalse((self.source / '.local/state/Proteus-settings-backups').exists())
        upgrade('--explicit-profile-fixture')
        self.assertTrue(legacy_marker.is_file())
        self.assertTrue(marker.is_file())
        for path in (named, fragment):
            self.assertEqual((installed / path).read_bytes(), after)
        self.assertEqual((installed / custom).read_bytes(), custom_bytes)
        self.assertEqual((installed / opted_out).read_bytes(), opted_out_bytes)
        marker.unlink()
        # Rechecking an already-current installation can finish even with no writes.
        upgrade('--explicit-profile-fixture')
        self.assertTrue(marker.is_file())

        # A failed named-profile update must not block the default profile repair.
        marker.unlink()
        unsupported = b'schema_version = 2\n' + before
        (installed / named).write_bytes(unsupported)
        (bundled / named).write_bytes(b'schema_version = 2\n' + after)
        self.profile.write_text('model = "restored"\n')
        self.assertIn('schema_version', upgrade().stderr)
        self.assertFalse(marker.exists())
        self.assertEqual((installed / named).read_bytes(), unsupported)
        self.assertEqual(tomllib.loads(self.profile.read_text())['modules']['session_storage'], 'conversation')

    def test_model_idle_policy_updates_pristine_profiles_once_even_after_v3(self):
        share = self.root / 'portable/share'
        bundled = share / 'configs'
        bundled.mkdir(parents=True)
        installed = self.agent / 'configs'
        (installed / '.stock-tool-policies-v3').touch()
        marker = installed / '.stock-model-idle-v1'
        script = share / SCRIPT.name
        script.write_bytes(SCRIPT.read_bytes())
        launcher = share / 'system_proxy.py'
        launcher.write_bytes((SCRIPT.parent / 'portable/system_proxy.py').read_bytes())
        old = (b'[components.model]\ncommand = "model-pack"\n'
               b'[components.model.exports.model.codex]\n')
        new = old.replace(b'command =', b'http_model_idle_ms = 300000\ncommand =')
        custom = {
            'tuned.config.toml': new.replace(b'300000', b'900000'),
            'wrapper.config.toml': old.replace(b'model-pack', b'my-wrapper'),
            'annotated.config.toml': old + b'# custom\n',
        }
        for name in ('config.toml', 'codex.config.toml', *custom):
            (installed / name).write_bytes(custom.get(name, old))
            (bundled / name).write_bytes(old)
        env = {'PATH': os.environ['PATH'], 'HOME': str(self.source), 'https_proxy': 'http://offline.invalid'}

        def launch():
            subprocess.run([sys.executable, str(launcher), '--seed-profiles', str(self.agent), '/bin/true'],
                           env=env, check=True)

        launch()
        self.assertFalse(marker.exists())
        for name in ('config.toml', 'codex.config.toml', *custom):
            (bundled / name).write_bytes(new)
        subprocess.run([sys.executable, str(script), 'upgrade-stock-tool-policies',
                        '--dry-run', '--home', str(self.source)], check=True, capture_output=True)
        self.assertFalse(marker.exists())
        self.assertEqual(self.profile.read_bytes(), old)
        backups = self.source / '.local/state/Proteus-settings-backups'
        self.assertFalse(backups.exists())
        launch()
        self.assertTrue(marker.is_file())
        destinations = [self.profile, installed / 'codex.config.toml']
        for dest in destinations:
            self.assertEqual(dest.read_bytes(), new)
        for name, data in custom.items():
            self.assertEqual((installed / name).read_bytes(), data)
        manifest, = backups.glob('*/manifest.json')
        saved = json.loads(manifest.read_text())
        self.assertCountEqual(saved.values(), map(str, destinations))
        for path in saved:
            self.assertEqual(Path(path).read_bytes(), old)
        # Restoring the original does not opt in again next launch.
        self.profile.write_bytes(old)
        launch()
        self.assertEqual(self.profile.read_bytes(), old)

        # Installing a newer Core after the timeout migration must still reach
        # an untouched profile, not a reverted or customized one.
        warm_marker = installed / '.stock-model-warm-v1'
        self.assertFalse(warm_marker.exists())
        warm = new.replace(b'command =', b'http_model_warm_limit = 1\ncommand =')
        for name in ('config.toml', 'codex.config.toml', *custom):
            (bundled / name).write_bytes(warm)
        launch()
        self.assertTrue(warm_marker.is_file())
        self.assertEqual(self.profile.read_bytes(), old)
        self.assertEqual(destinations[1].read_bytes(), warm)
        for name, data in custom.items():
            self.assertEqual((installed / name).read_bytes(), data)
        destinations[1].write_bytes(new)
        launch()
        self.assertEqual(destinations[1].read_bytes(), new)

    def test_model_limit_migration_can_skip_a_release_but_not_edit_embedded_text(self):
        changes = migration_helpers()['stock_tool_policy_updates']
        installed = self.agent / 'configs'
        bundled = self.root / 'bundle'
        bundled.mkdir()
        original = (b'[components.model]\ncommand = "model-pack"\n'
                    b'[components.model.exports.model.codex]\n')
        idle = b'http_model_idle_ms = 300000\n'
        warm = b'http_model_warm_limit = 1\n'
        new = original.replace(b'command =', idle + warm + b'command =')
        self.profile.write_bytes(original)
        (bundled / 'config.toml').write_bytes(new)
        for name, template in {
            'embedded.config.toml': b'prompt = """\n' + warm + b'"""\n' + new,
            'excess.config.toml': new.replace(warm, b'http_model_warm_limit = 65536\n'),
            'invalid.config.toml': new.replace(idle, b''),
            'mixed.config.toml': new + b'[components.model.exports.tool.other]\n',
        }.items():
            (installed / name).write_bytes(template.replace(idle, b'').replace(warm, b'')
                                           .replace(b'http_model_warm_limit = 65536\n', b''))
            (bundled / name).write_bytes(template)
        self.assertEqual(changes(installed, bundled, model_idle=True, model_warm=True),
                         {self.profile: new})

    def test_model_idle_policy_recognizes_pre_v3_but_not_embedded_text_or_mixed_components(self):
        changes = migration_helpers()['stock_tool_policy_updates']
        installed = self.agent / 'configs'
        bundled = self.root / 'bundle'
        bundled.mkdir()
        old = (b'[components.shell]\ncommand = "shell"\n'
               b'[components.model]\ncommand = "model"\n[components.model.exports.model.codex]\n')
        new = old.replace(b'command = "shell"', b'release_after_discovery = true\ncommand = "shell"')
        new = new.replace(b'command = "model"', b'http_model_idle_ms = 300000\ncommand = "model"')
        self.profile.write_bytes(old)
        (bundled / 'config.toml').write_bytes(new)
        for name, template in {
            'mixed.config.toml': new + b'[components.model.exports.tool.other]\n',
            'prompt.config.toml': b'prompt = """\nhttp_model_idle_ms = 300000\n"""\n',
        }.items():
            (bundled / name).write_bytes(template)
            (installed / name).write_bytes(template.replace(b'http_model_idle_ms = 300000\n', b''))
        self.assertEqual(changes(installed, bundled, model_idle=True), {self.profile: new})

    def test_incomplete_stock_scan_keeps_all_profiles_pending_until_retry(self):
        share = self.root / 'portable/share'
        bundled = share / 'configs'
        blocked = bundled / 'fragments'
        blocked.mkdir(parents=True)
        script = share / SCRIPT.name
        script.write_bytes(SCRIPT.read_bytes())
        installed = self.agent / 'configs'
        (installed / 'fragments').mkdir()
        old = b'[modules]\nhooks = ["codex_compact"]\n[components.files]\ncommand = "files"\n'
        new = old.replace(b'[modules]\n', b'[modules]\nhook_events.codex_compact = ["event"]\n')
        new = new.replace(b'command =', b'release_after_discovery = true\ncommand =')
        names = ('config.toml', 'fragments/work.toml')
        for name in names:
            (installed / name).write_bytes(old)
            (bundled / name).write_bytes(new)
        marker = installed / '.stock-tool-policies-v3'
        backup_dir = self.source / '.local/state/Proteus-settings-backups'
        blocked.chmod(0)
        try:
            if os.access(blocked, os.R_OK):
                self.skipTest('cannot make a directory unreadable for this user')
            for args in (['--dry-run'], []):
                result = subprocess.run([sys.executable, str(script), 'upgrade-stock-tool-policies',
                                         '--home', str(self.source), *args], capture_output=True, text=True)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn('fragments', result.stderr)
                self.assertFalse(marker.exists())
                self.assertFalse(backup_dir.exists())
                self.assertEqual([(installed / name).read_bytes() for name in names], [old, old])
        finally:
            blocked.chmod(0o700)
        subprocess.run([sys.executable, str(script), 'upgrade-stock-tool-policies',
                        '--home', str(self.source)], check=True, capture_output=True)
        self.assertTrue(marker.is_file())
        self.assertEqual([(installed / name).read_bytes() for name in names], [new, new])

    def test_stock_policy_scan_retries_a_repaired_named_profile(self):
        share = self.root / 'portable/share'
        bundled = share / 'configs'
        bundled.mkdir(parents=True)
        script = share / SCRIPT.name
        script.write_bytes(SCRIPT.read_bytes())
        installed = self.agent / 'configs'
        marker = installed / '.stock-tool-policies-v3'

        old = (b'[modules]\nhooks = ["codex_compact"]\n'
               b'[components.files]\ncommand = "files"\n'
               b'[components.files.exports.hook.codex_compact]\n')
        workers = old.replace(b'command =', b'release_after_discovery = true\ncommand =')
        new = workers.replace(b'[modules]\n',
                              b'[modules]\nhook_events.codex_compact = ["before_context"]\n')
        (bundled / 'config.toml').write_bytes(new)
        self.profile.write_bytes(old)
        temporary = {'bad-toml.config.toml': b'\n[unfinished', 'bad-utf8.config.toml': b'\n# \xff'}
        for name, damaged in temporary.items():
            (bundled / name).write_bytes(new)
            (installed / name).write_bytes(workers + damaged)

        command = [sys.executable, str(script), 'upgrade-stock-tool-policies',
                   '--home', str(self.source)]
        subprocess.run(command, check=True, capture_output=True, timeout=10)
        self.assertEqual(self.profile.read_bytes(), new)
        self.assertFalse(marker.exists())
        for name, damaged in temporary.items():
            self.assertEqual((installed / name).read_bytes(), workers + damaged)
            (installed / name).write_bytes(workers)
        subprocess.run(command, check=True, capture_output=True, timeout=10)
        self.assertTrue(marker.is_file())
        self.assertEqual([tomllib.loads((installed / name).read_text()) for name in temporary],
                         [tomllib.loads(new.decode())] * len(temporary))

    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory(prefix='proteus settings ')))
        self.source = self.root / 'old home'
        self.target = self.root / 'new home'
        self.agent = self.source / '.config/Proteus-harness'
        self.desktop = self.source / '.config/dev.proteus.native'
        (self.agent / 'configs/prompts').mkdir(parents=True)
        (self.desktop / 'desktop').mkdir(parents=True)
        self.archive = self.root / 'settings.tar.gz'
        self.profile = self.agent / 'configs/config.toml'
        self.profile.write_text('prompt = ' + json.dumps(str(self.agent / 'configs/prompts/a.md')) + '\n')
        (self.agent / 'configs/prompts/a.md').write_text('Test instructions\n')
        (self.desktop / 'desktop/default.json').write_text('{"theme":"dark"}')
        self.preference = self.desktop / 'preferences.json'
        self.preference.write_text(json.dumps({
            'visual_configs': {'bindings': {str(self.profile): str(self.desktop / 'desktop/default.json')}},
            'recent': [str(self.source / 'project')],
            'sessions': {'private-session': {}},
        }))

    def run_script(self, operation, archive=None, home=None, *options):
        return subprocess.run(
            [sys.executable, str(SCRIPT), operation, str(archive or self.archive),
             '--home', str(home or self.source), *options],
            capture_output=True, text=True,
        )

    def test_round_trip_relocates_bindings_preserves_prompt_and_backs_up_existing_files(self):
        for relative in ('secrets/key.json', 'sessions/journal.jsonl', 'environment', 'configs/.env', 'model-selections/old.json'):
            path = self.agent / relative
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text('PRIVATE')
        self.assertEqual(self.run_script('export').returncode, 0)
        with tarfile.open(self.archive) as archive:
            names = archive.getnames()
            self.assertFalse(any('secrets' in name or 'sessions' in name or '.env' in name or 'model-selections' in name for name in names))
        preview = self.run_script('restore', self.archive, self.target, '--dry-run')
        self.assertEqual(preview.returncode, 0, preview.stderr)
        self.assertFalse(self.target.exists())
        target_profile = self.target / '.config/Proteus-harness/configs/config.toml'
        target_profile.parent.mkdir(parents=True)
        target_profile.write_text('model = "previous"\n')
        result = self.run_script('restore', home=self.target)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(str(self.target / '.config/Proteus-harness/configs/prompts/a.md'), target_profile.read_text())
        restored = tomllib.loads(target_profile.read_text())
        self.assertEqual(restored['modules']['session_storage'], 'conversation')
        self.assertEqual(restored['components']['session-storage']['exports']['session_storage'], {'conversation': {}})
        prefs = json.loads((self.target / '.config/dev.proteus.native/preferences.json').read_text())
        self.assertNotIn('sessions', prefs)
        self.assertNotIn('recent', prefs)
        self.assertIn(str(target_profile), prefs['visual_configs']['bindings'])
        saved = list((self.target / '.local/state/Proteus-settings-backups').glob('*/0'))
        self.assertEqual(saved[0].read_text(), 'model = "previous"\n')
        backup = saved[0].parent
        self.assertEqual((backup / 'manifest.json').read_bytes(), (
            json.dumps({str(saved[0]): str(target_profile)}, indent=2) + '\n'
        ).encode())
        self.assertFalse(list(backup.glob('.settings-*')))
        self.assertEqual((backup / 'manifest.json').stat().st_mode & 0o777, 0o600)
        result = self.run_script('restore', home=self.target)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn('Restored 0', result.stdout)

    def test_relocate_only_rechecks_toml_when_spelling_or_semantics_can_change(self):
        relocate = migration_helpers()['relocate']
        roots = [('/old', '/new')]
        plain = b'schema_version = 1\n[profiles.code]\noptions = ["local", "/older/file"]\n'
        with patch.object(tomllib, 'loads', wraps=tomllib.loads) as parse:
            self.assertIs(relocate(plain, '.toml', roots), plain)
        self.assertEqual([call.args[0] for call in parse.call_args_list], [plain.decode()])

        old = b'label = ["/old/path", "/outside"]\n'
        moved = old.replace(b'/old/path', b'/new/path')
        with patch.object(tomllib, 'loads', wraps=tomllib.loads) as parse:
            self.assertEqual(relocate(old, '.toml', roots), moved)
        self.assertEqual([call.args[0] for call in parse.call_args_list],
                         [old.decode(), moved.decode()])

        with self.assertRaisesRegex(ValueError, 'Cannot safely relocate this TOML representation'):
            relocate(b'values = [{check = nan}]\n', '.toml', roots)
        with self.assertRaises(tomllib.TOMLDecodeError):
            # Rewriting the TOML literals is already invalid before semantic comparison.
            relocate(b'"/old/key" = 1\n"/new/key" = 2\n', '.toml', roots)

    def test_conflicting_relocated_json_keys_abort_before_writing_any_settings(self):
        old = str(self.source / 'project')
        new = str(self.target / 'project')
        bindings = [(old, 'first binding'), (new, 'other binding')]
        existing = self.target / '.config/dev.proteus.native/preferences.json'
        existing.parent.mkdir(parents=True)
        existing.write_bytes(b'{"theme": "local"}')
        for items in (bindings, bindings[::-1]):
            with self.subTest(first=items[0]):
                self.preference.write_text(json.dumps({'visual_configs': [{'bindings': dict(items)}]}))
                self.archive.unlink(missing_ok=True)
                result = self.run_script('export')
                self.assertEqual(result.returncode, 0, result.stderr)
                result = self.run_script('restore', home=self.target)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn('keys map to the same path', result.stderr)
                self.assertIn(new, result.stderr)
                self.assertEqual(existing.read_bytes(), b'{"theme": "local"}')
                self.assertFalse((self.target / '.config/Proteus-harness').exists())
                self.assertFalse((self.target / '.local/state/Proteus-settings-backups').exists())

    def test_backup_manifest_failure_rolls_back_replaced_and_new_settings(self):
        apply_settings = migration_helpers()['apply_settings']
        existing = self.root / 'destination/existing.toml'
        created = existing.with_name('new.toml')
        existing.parent.mkdir()
        previous = b'model = "previous"\n'
        existing.write_bytes(previous)
        changed = b'model = "changed"\n'
        added = b'model = "fixture"\n'

        stage = apply_settings.__globals__['staged_settings_file']

        @contextmanager
        def fail_backup_manifest(path, publish):
            with stage(path, publish) as draft:
                if path.name == 'manifest.json':
                    self.assertIn('Proteus-settings-backups', path.parts)
                    self.assertEqual(existing.read_bytes(), changed)
                    self.assertEqual(created.read_bytes(), added)
                    draft.write(b'{"partial":')
                    raise OSError('synthetic backup manifest write failure')
                yield draft

        state = self.root / 'state'
        with patch.dict(apply_settings.__globals__, staged_settings_file=fail_backup_manifest):
            with self.assertRaisesRegex(OSError, 'synthetic backup manifest write failure'):
                apply_settings(state, {existing: changed, created: added}, False)
        self.assertEqual(existing.read_bytes(), previous)
        self.assertFalse(created.exists())
        self.assertEqual(list((state / 'Proteus-settings-backups').glob('*/*')), [])

    def test_rollback_keeps_newer_edits_and_restores_untouched_settings(self):
        apply_settings = migration_helpers()['apply_settings']
        state = self.root / 'state'
        profiles = self.root / 'profiles'
        profiles.mkdir()
        untouched, edited, created, replaced = (profiles / f'{name}.toml'
                                                for name in ('untouched', 'edited', 'created', 'replaced'))
        untouched.write_bytes(b'old untouched')
        edited.write_bytes(b'old edited')
        replaced.write_bytes(b'old replaced')
        original = OSError('synthetic manifest publication failure')
        real_replace = os.replace

        def replace(source, target):
            if Path(target).name == 'manifest.json':
                # Another Desktop writer can publish by rename; a text editor
                # can instead edit the file in place without changing its size.
                newer = created.with_suffix('.tmp')
                newer.write_bytes(b'newer atomic edit')
                real_replace(newer, created)
                before = edited.stat()
                edited.write_bytes(b'newedit')
                os.utime(edited, ns=(before.st_atime_ns, before.st_mtime_ns + 2_000_000_000))
                replaced.unlink()
                replaced.mkdir()
                raise original
            return real_replace(source, target)

        with patch.object(os, 'replace', replace), self.assertRaises(OSError) as caught:
            apply_settings(state, dict.fromkeys((untouched, edited, created, replaced), b'updated'), False)
        self.assertIs(caught.exception, original)
        self.assertEqual(untouched.read_bytes(), b'old untouched')
        self.assertEqual(edited.read_bytes(), b'newedit')
        self.assertEqual(created.read_bytes(), b'newer atomic edit')
        self.assertTrue(replaced.is_dir())
        backups = {path.name: path.read_bytes()
                   for path in (state / 'Proteus-settings-backups').glob('*/*')}
        self.assertEqual(backups, {'1': b'old edited', '3': b'old replaced'})
        notes = '\n'.join(original.__notes__)
        for text in (str(edited), str(created), str(replaced), 'Settings changed after publication'):
            self.assertIn(text, notes)

    def test_rollback_restores_profiles_when_backup_rename_crosses_devices(self):
        apply_settings = migration_helpers()['apply_settings']
        state = self.root / 'state'
        profiles = self.root / 'profiles'
        profiles.mkdir()
        first, created, last = (profiles / f'{name}.toml' for name in ('first', 'created', 'last'))
        previous = {first: b'model = "first"\n', last: b'model = "last"\n'}
        changed = b'model = "changed"\n'
        for path, data in previous.items():
            path.write_bytes(data)
        real_replace = os.replace
        cross_device_attempts = []
        original = OSError('synthetic manifest publication failure')

        def replace(source, target):
            source, target = Path(source), Path(target)
            if target.name == 'manifest.json':
                self.assertTrue(all(path.read_bytes() == changed for path in (first, created, last)))
                raise original
            if source.is_relative_to(state) and target.parent == profiles:
                cross_device_attempts.append(target)
                raise OSError(errno.EXDEV, 'synthetic cross-device rollback')
            return real_replace(source, target)

        with patch.object(os, 'replace', replace), self.assertRaises(OSError) as error:
            apply_settings(state, dict.fromkeys((first, created, last), changed), False)
        self.assertIs(error.exception, original)
        self.assertEqual(cross_device_attempts, [last, first])
        self.assertEqual({path: path.read_bytes() for path in previous}, previous)
        self.assertFalse(created.exists())
        self.assertEqual(set(profiles.iterdir()), {first, last})
        backups = list((state / 'Proteus-settings-backups').glob('*/*'))
        self.assertEqual({path.name: path.read_bytes() for path in backups},
                         {'0': previous[first], '2': previous[last]})
        self.assertTrue(all(path.stat().st_mode & 0o777 == 0o600 for path in previous))

    def test_failed_rollback_preserves_cause_and_restores_earlier_files(self):
        apply_settings = migration_helpers()['apply_settings']
        state = self.root / 'state'
        first, created, last = (self.root / f'{name}.toml' for name in ('first', 'new', 'last'))
        first.write_bytes(b'old first')
        last.write_bytes(b'old last')
        real_replace = os.replace
        original = OSError('interrupted after rename')

        def replace(source, target):
            if target == last:
                if Path(source).is_relative_to(state):
                    raise OSError('cannot recover last')
                real_replace(source, target)
                raise original
            return real_replace(source, target)

        with patch.object(os, 'replace', replace), self.assertRaises(OSError) as caught:
            apply_settings(state, dict.fromkeys((first, created, last), b'updated'), False)
        self.assertIs(caught.exception, original)
        self.assertEqual(first.read_bytes(), b'old first')
        self.assertFalse(created.exists())
        saved, = (state / 'Proteus-settings-backups').glob('*/*')
        self.assertEqual(saved.read_bytes(), b'old last')
        self.assertEqual(saved.stat().st_mode & 0o777, 0o600)
        notes = '\n'.join(getattr(original, '__notes__', ()))
        for text in (str(last), str(saved), 'cannot recover last'):
            self.assertIn(text, notes)

    def test_settings_read_keeps_its_size_limit_across_ordinary_file_changes(self):
        read = migration_helpers()['read_settings']
        settings = self.root / 'active-settings.toml'
        replacement = self.root / 'next-settings.toml'
        exact = b'example = true\n'
        larger = exact + b'# updated\n'
        settings.write_bytes(exact)
        replacement.write_bytes(larger)
        open_file = Path.open

        def replace_before_open(path, *args, **kwargs):
            if path == settings and replacement.exists():
                replacement.replace(settings)
            return open_file(path, *args, **kwargs)

        with patch.dict(read.__globals__, {'MAX_FILE': len(exact)}):
            self.assertEqual(read(settings), exact)
            with patch.object(Path, 'open', replace_before_open):
                with self.assertRaisesRegex(ValueError, 'Settings file is too large'):
                    read(settings)
            self.assertEqual(settings.read_bytes(), larger)

            settings.write_bytes(exact)
            fstat = os.fstat

            def grow_after_stat(fd):
                info = fstat(fd)
                with settings.open('ab') as output:
                    output.write(larger[len(exact):])
                return info

            with patch.object(os, 'fstat', grow_after_stat):
                with self.assertRaisesRegex(ValueError, 'Settings file is too large'):
                    read(settings)
            self.assertEqual(settings.read_bytes(), larger)

    def test_export_and_restore_agree_on_transformed_member_and_manifest_limits(self):
        helpers = migration_helpers()
        export, read = helpers['export_archive'], helpers['read_archive']
        args = SimpleNamespace(home=self.source, agent_config=None, desktop_config=None, archive=self.archive)
        export(args)
        with tarfile.open(self.archive) as archive:
            total = sum(member.size for member in archive)
            manifest_size = archive.getmember('manifest.json').size
        self.archive.unlink()
        for limits in ({'MAX_TOTAL': total - 1}, {'MAX_FILE': manifest_size - 1}):
            with self.subTest(limits=limits), patch.dict(export.__globals__, limits):
                with self.assertRaises(ValueError):
                    export(args)
                self.assertFalse(self.archive.exists())
            self.archive.unlink(missing_ok=True)  # isolate the cases if an export wrongly succeeds
        with patch.dict(export.__globals__, {'MAX_TOTAL': total, 'MAX_FILE': manifest_size}):
            export(args)
            self.assertTrue(read(self.archive)[1])
        self.archive.unlink()

        # This preferences file is small on disk, but pretty-printing makes
        # the actual tar member larger than the importer can accept.
        self.preference.write_text(json.dumps({'samples': [1] * 512}, separators=(',', ':')))
        with patch.dict(export.__globals__, {'MAX_FILE': self.preference.stat().st_size}):
            with self.assertRaises(ValueError):
                export(args)
            self.assertFalse(self.archive.exists())

    def test_export_preferences_removes_window_state_and_preserves_portable_json(self):
        self.preference.write_text(
            '{"label":"старое","tabs":{"session":"inert"},"pinned_projects":["/sample/project"],'
            '"collapsed_projects":["/sample/closed"],"label":"Кириллица 🦋","pin":true}',
            encoding='utf-8',
        )
        result = self.run_script('export')
        self.assertEqual(result.returncode, 0, result.stderr)
        with tarfile.open(self.archive) as archive:
            member = archive.getmember('files/desktop/preferences.json')
            self.assertEqual(member.mode, 0o600)
            self.assertEqual(
                archive.extractfile(member).read(),
                '{\n  "label": "Кириллица 🦋",\n  "pin": true\n}\n'.encode(),
            )

    def test_export_rejects_bom_and_credentials_before_removing_window_state(self):
        for content, error in [
            (b'\xef\xbb\xbf{"tabs": {}}', 'Unexpected UTF-8 BOM'),
            (b'{"tabs":{"client-secret":"synthetic fixture"}}', 'Inline credential field'),
        ]:
            with self.subTest(error=error):
                self.preference.write_bytes(content)
                result = self.run_script('export')
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(error, result.stderr)
                self.assertFalse(self.archive.exists())

    def test_export_keeps_byte_decoder_for_a_preferences_directory_child(self):
        self.preference.unlink()
        self.preference.mkdir()
        (self.preference / 'serialized').write_bytes(
            '{"recent": ["inert"], "label": "Юникод"}'.encode('utf-16'),
        )
        result = self.run_script('export')
        self.assertEqual(result.returncode, 0, result.stderr)
        with tarfile.open(self.archive) as archive:
            self.assertEqual(
                archive.extractfile('files/desktop/preferences.json/serialized').read(),
                '{\n  "label": "Юникод"\n}\n'.encode(),
            )

    def test_restore_keeps_destination_window_state_and_replaces_portable_preferences(self):
        result = self.run_script('export')
        self.assertEqual(result.returncode, 0, result.stderr)
        destination = self.target / '.config/dev.proteus.native/preferences.json'
        destination.parent.mkdir(parents=True)
        # A local path can share the exporter's prefix; it must not be relocated.
        workspace = str(self.source / 'shared workspace')
        state = {
            'tabs': {'active': 'codex:local', 'roots': {'codex:local': {}}},
            'tabs_workspace': {'workspace': workspace, 'profile': None},
            'sessions': {'codex:local': {'title': 'Мой чат', 'pinned': True}},
            'pinned_projects': [workspace],
            'collapsed_projects': [workspace],
            'recent': [workspace],
        }
        original = json.dumps({'visual_configs': {}, **state}).encode()
        destination.write_bytes(original)
        preview = self.run_script('restore', self.archive, self.target, '--dry-run')
        self.assertEqual(preview.returncode, 0, preview.stderr)
        self.assertEqual(destination.read_bytes(), original)
        result = self.run_script('restore', home=self.target)
        self.assertEqual(result.returncode, 0, result.stderr)
        restored = json.loads(destination.read_bytes())
        self.assertEqual({key: restored.get(key) for key in state}, state)
        profile = str(self.target / '.config/Proteus-harness/configs/config.toml')
        self.assertIn(profile, restored['visual_configs']['bindings'])
        repeat = self.run_script('restore', home=self.target)
        self.assertEqual(repeat.returncode, 0, repeat.stderr)
        self.assertIn('Restored 0', repeat.stdout)

    def test_old_archive_cannot_supply_local_project_pins(self):
        relocate = migration_helpers()['relocate']
        destination = self.root / 'preferences.json'
        data = b'{"pinned_projects":["/old/project"],"show_frame_meter":true}'
        for local in (None, {}, {'pinned_projects': []}, {'pinned_projects': ['/old/local']}):
            with self.subTest(local=local):
                if local is not None:
                    destination.write_text(json.dumps(local))
                restored = relocate(data, '.json', [('/old', '/new')], preferences_at=destination)
                self.assertEqual(json.loads(restored), {'show_frame_meter': True, **(local or {})})

    def test_invalid_local_preferences_abort_before_any_restore(self):
        self.assertEqual(self.run_script('export').returncode, 0)
        destination = self.target / '.config/dev.proteus.native/preferences.json'
        destination.parent.mkdir(parents=True)
        destination.write_bytes(b'null')
        result = self.run_script('restore', home=self.target)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('preferences', result.stderr)
        self.assertEqual(destination.read_bytes(), b'null')
        self.assertFalse((self.target / '.config/Proteus-harness').exists())

    def test_schema_version_blocks_unknown_sources_and_destinations_before_restore(self):
        fragment = self.profile.with_name('fragment.json')
        fragment.write_text('{"schema_version":1}')
        self.profile.write_text('schema_version = 1\n')
        self.preference.write_text('{"schema_version":1,"theme":"dark"}')
        # Extension packages own their formats.
        package = self.desktop / 'extension-preferences/test.json'
        package.parent.mkdir()
        package.write_text('{"schema_version":42}')
        result = self.run_script('export')
        self.assertEqual(result.returncode, 0, result.stderr)

        for source, unknown in [
            (self.profile, b'schema_version = 2\n'),
            (fragment, b'{"schema_version":1.0}'),
            (self.preference, b'{"schema_version":true}'),
        ]:
            with self.subTest(source=source):
                original = source.read_bytes()
                source.write_bytes(unknown)
                rejected = self.root / 'unsupported.tar.gz'
                result = self.run_script('export', rejected)
                self.assertIn('schema_version', result.stderr)
                self.assertFalse(rejected.exists())
                source.write_bytes(original)

                destination = self.target / source.relative_to(self.source)
                destination.parent.mkdir(parents=True, exist_ok=True)
                destination.write_bytes(unknown)
                result = self.run_script('restore', home=self.target)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn('schema_version', result.stderr)
                self.assertEqual(destination.read_bytes(), unknown)
                self.assertFalse((self.target / '.local/state').exists())
                self.assertFalse((self.target / package.relative_to(self.source)).exists())
                destination.unlink()

        result = self.run_script('restore', home=self.target)
        self.assertEqual(result.returncode, 0, result.stderr)
        restored = self.target / self.profile.relative_to(self.source)
        self.assertEqual(tomllib.loads(restored.read_text())['schema_version'], 1)
        prefs = self.target / self.preference.relative_to(self.source)
        self.assertEqual(json.loads(prefs.read_bytes())['schema_version'], 1)

    def test_schema_version_rejects_future_archive_members_before_relocation(self):
        relocate = migration_helpers()['relocate']
        with self.assertRaisesRegex(ValueError, 'schema_version'):
            relocate(b'{"schema_version":2}', '.json', [], preferences_at=self.preference)
        with self.assertRaisesRegex(ValueError, 'schema_version'):
            relocate(b'schema_version = 2\n', '.toml', [], profile_at=self.profile)

    def test_schema_version_blocks_startup_upgrade_of_future_profiles_and_includes(self):
        child = self.profile.with_name('part.toml')
        child.write_text('schema_version = 2\n')
        for source in ('schema_version = 2\n', 'schema_version = 1\ninclude = "part.toml"\n'):
            self.profile.write_text(source)
            result = self.run_script('upgrade-startup', self.profile)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn('schema_version', result.stderr)
            self.assertEqual(self.profile.read_text(), source)
            self.assertFalse((self.source / '.local/state').exists())

    def test_storage_upgrade_preserves_legacy_profile_line_endings(self):
        backups = self.source / '.local/state/Proteus-settings-backups'
        for ending in (b'\n', b'\r\n'):
            for header, body in (
                (b'[modules]', b'context = "simple"'),
                (b'[modules] # keep exactly', b'context = "simple"'),
                (b'[modules]', b''),
                (b'modules = { context = "simple" }', b''),
                (b'name = "legacy"', b''),
                (b'[modules]', b'session_storage = "sqlite"'),
            ):
                with self.subTest(ending=ending, header=header, body=body):
                    source = ending.join((b'# fixture', header, body, b''))
                    self.profile.write_bytes(source)
                    first = self.run_script('upgrade-storage', self.profile)
                    self.assertEqual(first.returncode, 0, first.stderr)
                    migrated = self.profile.read_bytes()
                    if b'sqlite' in body:
                        self.assertEqual(migrated, source)
                    else:
                        self.assertIn(b'# fixture' + ending, migrated)
                        if header.startswith(b'[modules]'):
                            self.assertIn(header + ending + b'session_storage = "conversation"' + ending,
                                          migrated)
                        document = tomllib.loads(migrated.decode('utf-8'))
                        self.assertEqual(document['modules']['session_storage'], 'conversation')
                        if b'context' in body or b'context' in header:
                            self.assertEqual(document['modules']['context'], 'simple')
                    if ending == b'\r\n':
                        self.assertNotIn(b'\n', migrated.replace(ending, b''))
                    known_backups = sorted(backups.glob('*/0'))
                    second = self.run_script('upgrade-storage', self.profile)
                    self.assertEqual(second.returncode, 0, second.stderr)
                    self.assertEqual(self.profile.read_bytes(), migrated)
                    self.assertEqual(sorted(backups.glob('*/0')), known_backups)

    def test_restore_resolves_core_home_aliases_against_destination_home(self):
        relative = Path('.config/Proteus-harness/configs')
        fragment = relative / 'fragments/storage.toml'
        settings = b'[modules]\nsession_storage = "sqlite"\n'
        source_fragment = self.source / fragment
        source_fragment.parent.mkdir(parents=True)
        source_fragment.write_bytes(settings)
        for i, alias in enumerate(('~', '$HOME', '${HOME}')):
            with self.subTest(alias=alias):
                target = self.target / str(i)
                archive = self.root / f'settings-{i}.tar.gz'
                source = (f'include = "{alias}/{fragment.as_posix()}"\n'
                          '[modules]\ncontext = "simple"\n').encode()
                self.profile.write_bytes(source)
                exported = self.run_script('export', archive)
                self.assertEqual(exported.returncode, 0, exported.stderr)
                restored = self.run_script('restore', archive, target)
                self.assertEqual(restored.returncode, 0, restored.stderr)
                profile = target / relative / 'config.toml'
                self.assertEqual(profile.read_bytes(), source)
                self.assertEqual((target / fragment).read_bytes(), settings)
                self.assertEqual(self.profile.read_bytes(), source)
                self.assertEqual(source_fragment.read_bytes(), settings)
                retry = self.run_script('upgrade-storage', profile, target)
                self.assertEqual(retry.returncode, 0, retry.stderr)
                self.assertEqual(profile.read_bytes(), source)

    def test_storage_upgrade_reuses_root_but_reads_current_include_and_checks_output(self):
        upgrade = migration_helpers()['with_session_storage']
        root = 'include = "part.toml"\n[modules] # keep formatting\ncontext = "simple"\n'
        source = {self.profile: root.encode()}
        child = self.profile.with_name('part.toml')
        child.write_text('label = "first"\n')
        with patch.object(tomllib, 'loads', wraps=tomllib.loads) as parse:
            result = upgrade(self.profile, source, self.source)
        inputs = [call.args[0] for call in parse.call_args_list]
        self.assertEqual(inputs.count(root), 1)
        self.assertIn(result.decode(), inputs)
        self.assertIn(b'[modules] # keep formatting\nsession_storage = "conversation"\n', result)

        child.write_text('[modules]\nsession_storage = "sqlite"\n')
        self.assertEqual(upgrade(self.profile, source, self.source), root.encode())
        child.write_text('include = "config.toml"\n')
        with self.assertRaisesRegex(ValueError, 'Circular config include'):
            upgrade(self.profile, source, self.source)

    def test_deep_storage_includes_distinguish_a_leaf_from_a_back_edge(self):
        upgrade = migration_helpers()['with_session_storage']
        # Sibling files form a long chain, not a deeply nested directory.
        fragments = [self.profile.with_name(f'part{i}.toml') for i in range(1100)]
        files = {path: f'include = "{child.name}"\n'.encode()
                 for path, child in zip([self.profile, *fragments], fragments)}
        files[fragments[-1]] = b'[modules]\nsession_storage = "sqlite"\n'
        self.assertEqual(upgrade(self.profile, files, self.source), files[self.profile])
        files[fragments[-1]] = f'include = "{fragments[3].name}"\n'.encode()
        with self.assertRaises(ValueError) as exc:
            upgrade(self.profile, files, self.source)
        self.assertEqual(str(exc.exception), f'Circular config include: {fragments[3]}')

    def test_upgrade_storage_preserves_an_existing_included_storage_selection(self):
        shared = self.agent / 'configs/fragments/storage.toml'
        shared.parent.mkdir()
        shared.write_text('[modules]\nsession_storage = "sqlite"\n')
        modern = self.agent / 'configs/modern.config.toml'
        modern.write_text('include = ["fragments/storage.toml"]\n[modules]\ncontext = "simple"\n')
        legacy = 'modules = { context = "simple" }\n'
        self.profile.write_text(legacy)
        before = modern.read_bytes()
        command = [sys.executable, str(SCRIPT), 'upgrade-storage', '--home', str(self.source)]
        subprocess.run([*command, '--dry-run'], check=True, capture_output=True)
        self.assertEqual(self.profile.read_text(), legacy)
        result = subprocess.run(command, check=True, capture_output=True, text=True)
        self.assertIn('Updated 1', result.stdout)
        self.assertEqual(tomllib.loads(self.profile.read_text())['modules'],
                         {'context': 'simple', 'session_storage': 'conversation'})
        self.assertEqual(modern.read_bytes(), before)

    def test_restore_plans_sibling_profiles_before_upgrading_either(self):
        child = self.profile.with_name('a.config.toml')  # exported before config.toml
        child.write_text('prompt = "custom"\n')
        self.profile.write_text('include = "a.config.toml"\n[components.session-storage]\ncommand = "custom"\n')
        self.assertEqual(self.run_script('export').returncode, 0)
        for home in (self.target, self.source / '..' / self.target.name):
            result = self.run_script('restore', home=home)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn('choose an existing storage export', result.stderr)
            self.assertFalse(self.target.exists())

    def test_late_default_cannot_replace_an_inherited_selection(self):
        sibling = self.profile.with_name('late.config.toml')
        sibling.write_text('prompt = "custom"\n')
        shared = self.profile.with_name('shared.toml')
        shared.write_text('[modules]\nsession_storage = "sqlite"\n')
        self.profile.write_text('include = ["shared.toml", "late.config.toml"]\n')
        args = SimpleNamespace(home=self.source, agent_config=None, desktop_config=None,
                               operation='upgrade-storage', archive=None, dry_run=False)
        with self.assertRaisesRegex(ValueError, 'late.config.toml would override inherited storage'):
            migration_helpers()['upgrade_storage'](args)
        self.assertFalse((self.source / '.local/state').exists())
        self.assertEqual(sibling.read_text(), 'prompt = "custom"\n')
        self.profile.write_text('include = ["late.config.toml", "shared.toml"]\n')
        with patch('sys.stdout', new=io.StringIO()):
            migration_helpers()['upgrade_storage'](args)
        self.assertEqual(self.profile.read_text(), 'include = ["late.config.toml", "shared.toml"]\n')
        self.assertEqual(tomllib.loads(sibling.read_text())['modules']['session_storage'], 'conversation')

    def test_startup_migrates_only_the_stock_go_model_binding(self):
        convert = migration_helpers()['with_native_go']
        stock = ('[components.opencode-model]\ncommand = "proteus-opencode-module"\n'
                 '[components.opencode-model.exports.model.opencode]\n'
                 '[module_config.model.opencode]\nprovider = "opencode-go"\n'
                 'database_path = "/fixture/key-store"\n').encode()
        updated = convert(stock)
        profile = tomllib.loads(updated.decode())
        self.assertEqual(profile['components']['opencode-model']['command'], 'proteus-model-pack-module')
        self.assertEqual(profile['module_config']['model']['opencode'], {
            'implementation': 'opencode_go', 'provider': 'opencode-go', 'database_path': '/fixture/key-store',
        })
        self.assertEqual(convert(updated), updated)
        for custom in (stock + b'models_file = "/custom"\n', stock.replace(b'opencode-go', b'opencode-zen'),
                       b'include = ["parent.toml"]\n' + stock,
                       stock + b'[components.opencode-model.exports.workflow.opencode_loop]\n'):
            self.assertEqual(convert(custom), custom)

    def test_startup_migrates_crlf_stock_go_profile_without_changing_line_endings(self):
        stock = ('[modules]\r\nsession_storage = "conversation"\r\n'
                 '[components.opencode-model]\r\ncommand = "proteus-opencode-module"\r\n'
                 '[components.opencode-model.exports.model.opencode]\r\n'
                 '[module_config.model.opencode]\r\nprovider = "opencode-go"\r\n'
                 'database_path = "/fixture/key-store"\r\n').encode()
        expected = stock.replace(b'proteus-opencode-module', b'proteus-model-pack-module')
        expected = expected.replace(b'[module_config.model.opencode]\r\n',
                                    b'[module_config.model.opencode]\r\nimplementation = "opencode_go"\r\n')
        self.profile.write_bytes(stock)
        for _ in range(2):
            subprocess.run([sys.executable, SCRIPT, 'upgrade-startup', self.profile,
                            '--home', str(self.source)], check=True, capture_output=True, timeout=10)
            self.assertEqual(self.profile.read_bytes(), expected)
        backup, = (self.source / '.local/state/Proteus-settings-backups').glob('*/0')
        self.assertEqual(backup.read_bytes(), stock)

        convert = migration_helpers()['with_native_go']
        for custom in (stock.replace(b'opencode-go', b'opencode-zen'),
                       stock + b'models_file = "/custom"\r\n',
                       b'include = ["parent.toml"]\r\n' + stock):
            self.assertEqual(convert(custom), custom)

    def test_empty_overrides_follow_portable_locations_not_working_directory(self):
        env = {'HOME': str(self.source), 'PROTEUS_CONFIG_HOME': '', 'XDG_CONFIG_HOME': '', 'XDG_STATE_HOME': ''}
        subprocess.run([sys.executable, SCRIPT, 'export', self.archive], env=env, cwd=self.root,
                       check=True, capture_output=True)
        with tarfile.open(self.archive) as archive:
            self.assertEqual(json.load(archive.extractfile('manifest.json'))['roots'],
                             {'agent': str(self.agent), 'desktop': str(self.desktop)})
        env['HOME'] = str(self.target)
        subprocess.run([sys.executable, SCRIPT, 'restore', self.archive], env=env, cwd=self.root,
                       check=True, capture_output=True)
        self.assertTrue((self.target / self.profile.relative_to(self.source)).is_file())
        self.assertTrue((self.target / '.local/state/Proteus-settings-backups').is_dir())
        self.assertFalse((self.root / 'Proteus-settings-backups').exists())

    def test_home_override_isolates_environment_and_explicit_root_takes_precedence(self):
        external = self.root / 'external agent'
        (external / 'configs').mkdir(parents=True)
        (external / 'configs/config.toml').write_text('model = "external"\n')
        with patch.dict(os.environ, {'PROTEUS_CONFIG_HOME': str(external), 'XDG_CONFIG_HOME': str(external)}):
            result = self.run_script('export')
            self.assertEqual(result.returncode, 0, result.stderr)
            with tarfile.open(self.archive) as archive:
                config = archive.extractfile('files/agent/configs/config.toml').read().decode()
                self.assertEqual(config, self.profile.read_text())
            explicit = self.root / 'explicit.tar.gz'
            result = self.run_script('export', explicit, self.source, '--agent-config', str(external))
            self.assertEqual(result.returncode, 0, result.stderr)
            with tarfile.open(explicit) as archive:
                self.assertEqual(archive.extractfile('files/agent/configs/config.toml').read(), b'model = "external"\n')

    def test_restore_reads_tar_members_in_order_without_requiring_an_index(self):
        import hashlib

        read = migration_helpers()['read_archive']
        long_path = 'files/agent/configs/' + 'portable-ü' * 14 + '.txt'
        files = {long_path: b'portable settings', 'files/desktop/desktop/empty': b''}
        manifest = {'schema': 1, 'roots': {'agent': '/source/agent', 'desktop': '/source/desktop'},
                    'files': {name: hashlib.sha256(data).hexdigest() for name, data in files.items()}}
        with tarfile.open(self.archive, 'w:gz', format=tarfile.PAX_FORMAT) as archive:
            for name, data in [*files.items(), ('manifest.json', json.dumps(manifest).encode())]:
                member = tarfile.TarInfo(name)
                member.size = len(data)
                archive.addfile(member, io.BytesIO(data))
        with patch.object(tarfile, 'open', wraps=tarfile.open) as open_tar:
            actual, restored = read(self.archive)
        self.assertEqual(actual, manifest)
        self.assertEqual(list(restored.items()), list(files.items()))
        capability = {'stream': True} if sys.version_info >= (3, 13) else {}
        open_tar.assert_called_once_with(self.archive, 'r:gz', **capability)

    def test_restore_rejects_distinct_members_with_one_destination(self):
        source_agent = self.root / 'source-agent'
        source_desktop = self.root / 'source-desktop'
        for path, label in ((source_agent / 'configs/appearance.json', 'agent'),
                            (source_desktop / 'desktop/configs/appearance.json', 'desktop')):
            path.parent.mkdir(parents=True)
            path.write_text(json.dumps({'value': label}))
        exported = self.run_script('export', self.archive, self.source,
                                   '--agent-config', str(source_agent),
                                   '--desktop-config', str(source_desktop))
        self.assertEqual(exported.returncode, 0, exported.stderr)
        shared = self.target / 'shared'
        (shared / 'branch').mkdir(parents=True)
        installed = shared / 'desktop/configs/appearance.json'
        installed.parent.mkdir(parents=True)
        installed.write_bytes(b'{"value": "preserved local settings"}')
        for agent in (shared / 'desktop', shared / 'branch/../desktop'):
            for mode in ((), ('--dry-run',)):
                restored = self.run_script('restore', self.archive, self.target,
                                           '--agent-config', str(agent),
                                           '--desktop-config', str(shared), *mode)
                self.assertNotEqual(restored.returncode, 0)
                self.assertIn('Multiple settings files resolve to the same destination', restored.stderr)
                self.assertEqual(installed.read_bytes(), b'{"value": "preserved local settings"}')
                self.assertFalse((self.target / '.local/state').exists())

    def test_archive_paths_and_links_are_rejected_before_writing(self):
        for name, link in [('../outside', False), ('/tmp/outside', False), ('files/agent/configs/link', True)]:
            with self.subTest(name=name):
                archive_path = self.root / 'hostile.tar.gz'
                with tarfile.open(archive_path, 'w:gz') as archive:
                    entry = tarfile.TarInfo(name)
                    if link:
                        entry.type = tarfile.SYMTYPE
                        entry.linkname = '/etc/passwd'
                        archive.addfile(entry)
                    else:
                        entry.size = 1
                        archive.addfile(entry, io.BytesIO(b'x'))
                self.assertNotEqual(self.run_script('restore', archive_path, self.target).returncode, 0)
                self.assertFalse(self.target.exists())

    def test_export_does_not_open_excluded_subtrees(self):
        excluded = self.agent / 'configs/prompts/sessions'
        (excluded / 'old').mkdir(parents=True)
        (excluded / 'old/transcript.txt').write_text('not a setting')
        cache = self.agent / 'configs/cache'
        (cache / 'shards').mkdir(parents=True)
        (cache / 'shards/old.txt').write_text('cached data')
        kept = self.agent / 'configs/prompts/a.md'
        scan = os.scandir
        scanned = []

        def record(directory):
            scanned.append(Path(directory))
            return scan(directory)

        args = SimpleNamespace(home=self.source, agent_config=None, desktop_config=None,
                               archive=self.archive)
        with patch.object(os, 'scandir', side_effect=record):
            migration_helpers()['export_archive'](args)

        self.assertNotIn(excluded, scanned)
        self.assertNotIn(cache, scanned)
        with tarfile.open(self.archive) as archive:
            path = 'files/agent/configs/prompts/a.md'
            self.assertEqual(archive.extractfile(path).read(), kept.read_bytes())
            self.assertFalse(any('/sessions/' in name or '/cache/' in name for name in archive.getnames()))

    def test_export_refuses_incomplete_directory_scan_and_retries_cleanly(self):
        folder = self.agent / 'configs/prompts'
        (folder / 'required.md').write_text('required')
        folder.chmod(0)
        try:
            if os.access(folder, os.R_OK):
                self.skipTest('cannot make a directory unreadable for this user')
            result = self.run_script('export')
            self.assertNotEqual(result.returncode, 0)
            self.assertIn('prompts', result.stderr)
            self.assertFalse(self.archive.exists())
        finally:
            folder.chmod(0o700)
        result = self.run_script('export')
        self.assertEqual(result.returncode, 0, result.stderr)
        with tarfile.open(self.archive) as archive:
            self.assertEqual(archive.extractfile('files/agent/configs/prompts/required.md').read(), b'required')

    def test_export_refuses_linked_files_and_inline_credentials(self):
        link = self.agent / 'configs/linked'
        link.symlink_to(self.profile)
        result = self.run_script('export')
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('Symlink', result.stderr)
        link.unlink()
        self.profile.write_text('[provider]\napi_key = "PRIVATE"\n')
        result = self.run_script('export')
        self.assertNotEqual(result.returncode, 0)
        self.assertNotIn('PRIVATE', result.stderr)
        self.assertFalse(self.archive.exists())


if __name__ == '__main__':
    unittest.main()
