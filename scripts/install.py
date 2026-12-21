#!/usr/bin/env python3
"""Install an official Linux release without a checkout or a compiler."""
import argparse
import fcntl
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import zlib

REPO = "Proteus-harness/Proteus-desktop"
ARCH = "linux-x86_64"
MAX_DOWNLOAD = 512 * 1024**2
# All bundles are local files. Use GzipFile's bounded output buffer, not
# r|gz's queue of fully inflated input blocks, even for sequential reads.
BUNDLE_READ_MODE = "r:gz"
NUMBER = r"(?:0|[1-9][0-9]*)"
PART = rf"(?:{NUMBER}|[0-9A-Za-z-]*[A-Za-z-][0-9A-Za-z-]*)"
VERSION = rf"{NUMBER}\.{NUMBER}\.{NUMBER}(?:-{PART}(?:\.{PART})*)?"
# Shared by the standalone installer and Linux CLI archive assembler.
TUI_EXECUTABLE = "bin/proteus-tui"
CLI_EXECUTABLES = ("bin/proteus", TUI_EXECUTABLE)
CLI_CONFIG = "share/configs/config.toml"
RELEASE_RECORD = "share/release-sources.json"
UPDATER = "share/install.py"
CLI_ARCHIVE_REQUIRED = (*CLI_EXECUTABLES, CLI_CONFIG, UPDATER, RELEASE_RECORD)
CLI_OMIT = ("proteus-native", "install-shortcut", "bin/proteus-native",
            "share/extensions", "share/icons")
DESKTOP_HELPERS = ("share/system_proxy.py", "share/settings-migration.py")
LAUNCHER = '''#!/bin/sh
set -eu
here=$(dirname "$(readlink -f "$0")")
case "${1-}" in
    update|rollback) exec python3 "$here/share/install.py" "$@" ;;
esac
export PROTEUS_CONFIG_HOME="${PROTEUS_CONFIG_HOME:-${XDG_CONFIG_HOME:-$HOME/.config}/Proteus-harness}"
export PATH="$here/bin:$PATH"
exec "$here/bin/proteus" "$@"
'''


def require(ok, message):
    if not ok:
        raise ValueError(message)


def reports_version(output, expected):
    """Compare the release field, excluding the optional build revision."""
    return output.partition(" (")[0].split()[-1:] == [expected]


def version_key(version):
    require(re.fullmatch(VERSION, version), f"Некорректная версия {version}")
    numbers, _, suffix = version.partition("-")
    fields = tuple((0, int(x)) if x.isdigit() else (1, x) for x in suffix.split("."))
    return tuple(map(int, numbers.split("."))), not suffix, fields


def asset_name(version, cli, *, inventory=None):
    # The original 0.2.0 release predates the separate CLI package.
    # Resolve the same fallback when listing assets and reading SHA256SUMS.
    if cli and version == "0.2.0" and inventory is not None:
        cli = any("Proteus-cli-" in item for item in inventory)
    return f"Proteus{'-cli' if cli else ''}-{version}-{ARCH}.tar.gz"


def latest(releases, cli=False):
    versions = []
    for item in releases:
        tag = item["tag_name"]
        if item["draft"] or not re.fullmatch("v" + VERSION, tag):
            continue
        version = tag[1:]
        names = {asset["name"] for asset in item["assets"]}
        if {asset_name(version, cli, inventory=names), "SHA256SUMS"} <= names:
            versions.append(version)
    require(versions, "Не найден выпуск Proteus для Linux x86_64")
    return max(versions, key=version_key)


def fetch(url):
    import urllib.request

    class HttpsRedirect(urllib.request.HTTPRedirectHandler):
        def redirect_request(self, req, fp, code, msg, headers, newurl):
            require(newurl.startswith("https://"), "Ожидалось перенаправление HTTPS")
            return super().redirect_request(req, fp, code, msg, headers, newurl)

    return urllib.request.build_opener(HttpsRedirect).open(url, timeout=45)


def read_small(url, limit):
    with fetch(url) as response:
        data = response.read(limit + 1)
    require(len(data) <= limit, "Слишком большой ответ сервера")
    return data.decode()


def checksum(sums, name):
    matches = [digest for line in sums.splitlines()
               for digest, _, file in [line.partition("  ")] if file == name]
    require(len(matches) == 1 and re.fullmatch("[0-9a-fA-F]{64}", matches[0]),
            f"В SHA256SUMS нет однозначной контрольной суммы для {name}")
    return matches[0].lower()


def download(directory, version, cli):
    base = f"https://github.com/{REPO}/releases/download/v{version}"
    sums = read_small(f"{base}/SHA256SUMS", 65536)
    name = asset_name(version, cli, inventory=sums.splitlines())
    digest = checksum(sums, name)
    print(f"Загрузка {name}", flush=True)
    archive = directory / name
    with fetch(f"{base}/{name}") as response, archive.open("xb") as output:
        while block := response.read(1024**2):
            require(output.tell() + len(block) <= MAX_DOWNLOAD, "Слишком большой архив")
            output.write(block)
    return archive, digest


def cli_member(relative):
    return not any(relative == p or relative.startswith(p + "/") for p in CLI_OMIT)


def bundle_members(archive):
    """Stream by TarInfo, never by name or link: earlier headers are not needed."""
    # tarfile still caches every header on supported Python versions.
    while (member := archive.next()) is not None:
        archive.members.clear()
        yield member


def unpack(archive, digest, target, cli):
    # Keep the verified file open through extraction.
    seen = set()
    total = 0
    with archive.open("rb") as stream:
        require(os.fstat(stream.fileno()).st_size <= MAX_DOWNLOAD, "Слишком большой архив")
        require(hashlib.file_digest(stream, "sha256").hexdigest() == digest,
                f"Не совпала SHA-256 для {archive.name}")
        stream.seek(0)
        with tarfile.open(fileobj=stream, mode=BUNDLE_READ_MODE) as tar:
            for member in bundle_members(tar):
                parts = member.name.split("/")
                total += member.size
                require(parts[0] == "Proteus" and all(x not in ("", ".", "..") for x in parts)
                        and (member.isfile() or member.isdir()) and member.name not in seen
                        and len(seen) < 50000 and total <= 2 * 1024**3,
                        f"Некорректная запись архива {member.name!r}")
                seen.add(member.name)
                relative = "/".join(parts[1:])
                if member.isdir() or (cli and not cli_member(relative)):
                    continue
                path = target / relative
                path.parent.mkdir(parents=True, exist_ok=True)
                with tar.extractfile(member) as src, path.open("xb") as dest:
                    shutil.copyfileobj(src, dest)
                path.chmod(0o755 if member.mode & 0o111 else 0o644)


def incomplete_desktop_helper(root):
    """Check the retained-Portable layout without changing its receipt contract."""
    for relative in DESKTOP_HELPERS:
        helper = root / relative
        if not helper.is_file() or not helper.stat().st_size:
            return relative
    return None


def desktop_helper_error(root):
    # Checking bin/proteus-native --version does not exercise the launcher.
    for relative in DESKTOP_HELPERS:
        helper = root / relative
        try:
            data = helper.read_bytes() if helper.is_file() else b""
        except OSError as error:
            return f"Неполная поставка Desktop: не удалось прочитать {relative}: {error}"
        if not data:
            return f"Неполная поставка Desktop: отсутствует или пуст {relative}"
        try:
            compile(data, str(helper), "exec", dont_inherit=True)
        except SyntaxError as error:
            return f"Некорректный Python в {relative}: {error}"
    return None

def validate(path, commands):
    record = json.loads((path / RELEASE_RECORD).read_text())
    version = record["version"]
    require(version_key(version) >= version_key("0.2.0"), "Требуется Proteus 0.2.0 или новее")
    require(record["platform"]["os"] == "Linux" and record["platform"]["architecture"] == "x86_64",
            "Другая платформа в манифесте")
    files = list(CLI_EXECUTABLES)
    if "proteus-native" in commands:
        files += ["proteus-native", "bin/proteus-native"]
        if error := desktop_helper_error(path):
            raise ValueError(error)
    for name in files:
        require((path / name).is_file() and os.access(path / name, os.X_OK),
                f"Нет исполняемого файла {name}")
    require((path / CLI_CONFIG).is_file() and
            (path / "share/modules/model-pack/module.json").is_file(), "Неполная поставка Proteus")
    subprocess.run([path / TUI_EXECUTABLE, "--version"], check=True,
                   stdout=subprocess.DEVNULL, timeout=20)
    for name in commands:
        output = subprocess.check_output([path / "bin" / name, "--version"], text=True, timeout=20)
        require(reports_version(output, version),
                f"Версия {name} отличается от манифеста")
    return version


def seed_profiles(path):
    home = Path(os.environ.get("XDG_CONFIG_HOME") or Path.home() / ".config")
    config = Path(os.environ.get("PROTEUS_CONFIG_HOME") or home / "Proteus-harness") / "configs"
    source = path / "share/configs"
    for item in source.rglob("*"):
        if item.is_file():
            publish_profile(item, config / item.relative_to(source))


def _publish_new_file(staged, dest):
    """Atomically fill an empty name, including on Linux filesystems without hard links."""
    import errno

    try:
        os.link(staged, dest)
    except FileExistsError:
        pass  # Another launch filled this slot; keep its complete file.
    except OSError as error:
        if sys.platform != "linux" or error.errno not in (errno.EPERM, errno.EOPNOTSUPP, errno.EMLINK, errno.ENOSYS):
            raise
        # This script is also distributed alone, without the checkout's build helpers.
        try:
            import ctypes
            rename = ctypes.CDLL(None, use_errno=True).renameat2
        except (ImportError, AttributeError):
            raise error from None
        at_fdcwd, no_replace = -100, 1
        rename.argtypes = (ctypes.c_int, ctypes.c_char_p, ctypes.c_int, ctypes.c_char_p, ctypes.c_uint)
        rename.restype = ctypes.c_int
        if rename(at_fdcwd, os.fsencode(staged), at_fdcwd, os.fsencode(dest), no_replace):
            code = ctypes.get_errno()
            if code != errno.EEXIST:
                raise OSError(code, os.strerror(code), staged, None, dest) from error


def publish_profile(item, dest):
    """Installer and launcher share the same no-replace write, after close succeeds."""
    if os.path.lexists(dest):
        return
    dest.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=dest.parent, prefix=".seed-") as stage:
        with tempfile.NamedTemporaryFile(dir=stage, delete=False) as temp, item.open("rb") as data:
            shutil.copyfileobj(data, temp)
        _publish_new_file(temp.name, dest)


def menu_entry(root, prefix):
    data = Path(os.environ.get("XDG_DATA_HOME") or Path.home() / ".local/share")
    entry = data / "applications/dev.proteus.native.desktop"
    entry.parent.mkdir(parents=True, exist_ok=True)
    if os.path.lexists(entry):
        print(f"Сохранён существующий ярлык {entry}")
        return
    # The existing portable shortcut resolves symlinks. Keep this one on
    # the stable path across upgrades, including upgrades from v0.2.0.
    # Desktop entries are UTF-8 even if Python started in an ASCII locale.
    # Recover native path bytes first: str(path) may contain surrogate escapes.
    try:
        launcher = os.fsencode(prefix / "bin/proteus-native").decode("utf-8")
        icon = os.fsencode(root / "current/share/icons/proteus-native.svg").decode("utf-8")
    except UnicodeDecodeError as error:
        raise OSError("Путь ярлыка не записывается в UTF-8") from error
    escaped = re.sub(r'(["`$])', r'\\\\\1', launcher.replace("\\", "\\\\\\\\")).replace("%", "%%")
    icon = icon.replace("\\", "\\\\")
    with tempfile.TemporaryDirectory(dir=entry.parent, prefix=".menu-") as stage:
        staged = Path(stage) / "entry"
        with staged.open("x", encoding="utf-8") as f:
            f.write(f"""[Desktop Entry]
Type=Application
Name=Proteus
Exec=/usr/bin/env "{escaped}"
Icon={icon}
Terminal=false
Categories=Development;
StartupWMClass=dev.proteus.native
""")
        _publish_new_file(staged, entry)


def selected(root):
    link = root / "current"
    if not os.path.lexists(link):
        return None
    target = link.readlink() if link.is_symlink() else None
    require(target is not None and target.parent == Path("versions"), f"Занят путь {link}")
    return snapshot(root, target.name)


def snapshot(root, name):
    path = root / "versions" / name
    require(re.fullmatch(r"release-[a-z0-9_]+", name) and not path.is_symlink()
            and (path / ".installed.json").is_file(), f"Нет управляемой версии {name}")
    return path


def installed_version(path, commands, *, probe=True):
    record = json.loads((path / ".installed.json").read_text())
    cli = "proteus-native" not in commands
    require(record.get("cli") is cli and (path / "bin/proteus-native").is_file() != cli,
            f"Другой тип установки в {path}")
    launcher = path / "proteus"
    updater = path / UPDATER
    require(launcher.is_file() and os.access(launcher, os.X_OK) and updater.is_file(),
            f"Неполная установка в {path}")
    if probe:
        # The activated launcher needs this updater for its next update or
        # rollback. Validate syntax without executing an inactive script.
        source = updater.read_bytes()
        require(source.strip(), f"Пустой файл обновления {updater}")
        try:
            compile(source, str(updater), "exec", dont_inherit=True)
        except SyntaxError as error:
            raise ValueError(f"Повреждён файл обновления {updater}: {error.msg}") from None
        require(record["version"] == validate(path, commands),
                f"Версия установки отличается от манифеста в {path}")
    return record["version"]


def activate(root, tmp, commands, *, target=None, bundle=None):
    # No target for a link-only repair. Never remove a pre-existing snapshot.
    # Repeat the lightweight ownership check after downloads and version probes.
    links = bind(root.parent.parent, root, commands)
    created = []
    try:
        if bundle is not None:
            (root / "versions").mkdir(exist_ok=True)
            target = Path(tempfile.mkdtemp(prefix="release-", dir=root / "versions"))
            os.replace(bundle, target)
        for link, command in links.items():
            link.parent.mkdir(parents=True, exist_ok=True)
            link.symlink_to(command)
            created.append(link)
        if target is not None:
            (tmp / "next").symlink_to(target.relative_to(root))
            os.replace(tmp / "next", root / "current")
        return links
    except BaseException as failure:
        # A handled interruption may arrive *after* the switch. Never tear
        # down a committed release or one whose state cannot be determined.
        if target is not None:
            try:
                active = (root / "current").resolve() == target
            except (OSError, RuntimeError) as error:
                failure.add_note(f"Проверьте активную версию {target}: {error}")
                raise failure from None
            if active:
                failure.add_note(f"Уже активирована версия в {target}")
                raise
        for link in reversed(created):
            try:
                if link.is_symlink() and link.readlink() == links[link]:
                    link.unlink(missing_ok=True)
            except OSError as error:
                failure.add_note(f"Не удалось убрать ссылку {link}: {error}")
        if bundle is not None and target is not None:
            try:
                shutil.rmtree(target)
            except OSError as error:
                failure.add_note(f"Не удалось убрать неактивную версию {target}: {error}")
        raise


def bind(prefix, root, commands):
    links = {}
    for command in commands:
        link = prefix / "bin" / command
        target = root / "current" / command
        if os.path.lexists(link):
            require(link.is_symlink() and link.readlink() == target,
                    f"Уже существует {link}. Сохраните его или выберите другой --prefix при установке.")
        else:
            links[link] = target
    return links


def install(options, root, tmp):
    prefix = root.parent.parent
    active = selected(root)
    state = json.loads((active / ".installed.json").read_text()) if active else {}
    if options.command != "install":
        require(active, "Proteus ещё не установлен")
    cli = state.get("cli", options.cli)
    require(not options.cli or cli, "В этом префиксе уже установлен Desktop")
    # Only public commands get links and track the release version. TUI has its own version.
    commands = ("proteus",) if cli else ("proteus", "proteus-native")
    if options.command == "rollback":
        require(state.get("previous"), "Предыдущей версии нет")
        prior = snapshot(root, state["previous"])
        version = installed_version(prior, commands)
        activate(root, tmp, commands, target=prior)
        print(f"Восстановлен Proteus {version}. Откройте приложение заново.")
        return
    # Availability is independent of whether public command links can be
    # repaired. Still preflight them before any install or update mutation.
    links = None if options.check else bind(prefix, root, commands)

    def ensure_shortcut():
        if cli or options.no_shortcut:
            return
        try:
            menu_entry(root, prefix)
        except OSError as error:
            print(f"Не удалось создать ярлык. Запустите proteus-native. {error}", file=sys.stderr)

    def repair_commands():
        if options.command != "install" or options.check:
            return
        installed_version(active, commands, probe=bool(links))
        if links:
            restored = activate(root, tmp, commands)
            if restored:
                print("Восстановлены команды: " + ", ".join(link.name for link in restored))
        ensure_shortcut()

    wanted = options.version
    if not options.archive:
        if not wanted:
            url = f"https://api.github.com/repos/{REPO}/releases?per_page=100"
            wanted = latest(json.loads(read_small(url, 8 * 1024**2)), cli)
        wanted = wanted.removeprefix("v")
        require(version_key(wanted) >= version_key("0.2.0"), "Нужна версия 0.2.0 или новее")
        if active and version_key(wanted) <= version_key(state["version"]):
            if wanted == state["version"]:
                repair_commands()
            print(f"Установлен Proteus {state['version']}. Обновлений нет.")
            return
        if options.check:
            print(f"Доступен Proteus {wanted}")
            return
        archive, digest = download(tmp, wanted, cli)
    else:
        archive = options.archive
        digest = checksum(archive.with_name("SHA256SUMS").read_text(), archive.name)

    bundle = tmp / "package"
    bundle.mkdir()
    unpack(archive, digest, bundle, cli)
    actual = validate(bundle, commands)
    require(not wanted or wanted == actual, "Версия архива отличается от запрошенной")
    repairing_bundle = False
    if active:
        require(version_key(actual) >= version_key(state["version"]), "Для отката используйте proteus rollback")
        if digest == state["sha256"]:
            require(actual == state["version"], "Версия архива отличается от установленной записи")
            # An explicit reinstall can recover a damaged launcher helper.
            # Activate a fresh generation; never overwrite the old private files.
            repairing_bundle = (options.command == "install" and options.archive is not None
                                and not cli and desktop_helper_error(active) is not None)
            if not repairing_bundle:
                repair_commands()
                print(f"Уже установлен Proteus {actual}")
                return
    # The published 0.2.0 has no updater. New releases supply their own.
    updater = bundle / UPDATER
    if not updater.is_file():
        shutil.copyfile(__file__, updater)
    subprocess.run([sys.executable, "-I", str(updater), "--help"], check=True,
                   stdout=subprocess.DEVNULL, timeout=15)
    (bundle / "proteus").write_text(LAUNCHER)
    (bundle / "proteus").chmod(0o755)
    previous = active.name if active else None
    if repairing_bundle:
        previous = state.get("previous")  # Do not offer the broken generation for rollback.
    (bundle / ".installed.json").write_text(json.dumps({
        "version": actual, "sha256": digest, "cli": cli, "previous": previous,
    }))
    seed_profiles(bundle)
    activate(root, tmp, commands, bundle=bundle)
    print(f"Установлен Proteus {actual} · {prefix / 'bin/proteus'}")
    if not active:
        ensure_shortcut()
    if str(prefix / "bin") not in os.get_exec_path():
        print(f"Добавьте в PATH папку {prefix / 'bin'}")
    if active:
        print("Откройте приложение заново. Для отмены выполните proteus rollback.")


def main():
    parser = argparse.ArgumentParser(description="Установка, обновление и откат Proteus для Linux x86_64.")
    parser.add_argument("command", nargs="?", choices=["install", "update", "rollback"], default="install")
    parser.add_argument("--prefix", type=Path, help="папка установки (по умолчанию ~/.local)")
    parser.add_argument("--cli", action="store_true", help="только Core, TUI и модули")
    parser.add_argument("--no-shortcut", action="store_true", help="без ярлыка в меню приложений")
    source = parser.add_mutually_exclusive_group()
    source.add_argument("--version", help="номер выпуска, например 0.2.0")
    source.add_argument("--archive", type=Path, help="локальный архив с SHA256SUMS в той же папке")
    parser.add_argument("--check", action="store_true", help="только проверить наличие обновления")
    args = parser.parse_args()
    require(sys.version_info >= (3, 11), "Нужен Python 3.11 или новее")
    require(sys.platform == "linux" and platform.machine() == "x86_64", "Поддерживается Linux x86_64")
    libc, number = platform.libc_ver()
    require(libc == "glibc" and tuple(map(int, number.split("."))) >= (2, 39), "Нужна glibc 2.39+")
    if args.command == "install":
        root = (args.prefix or Path.home() / ".local").expanduser().resolve() / "share/proteus"
    else:
        require(not (args.prefix or args.cli or args.no_shortcut), "Выберите параметры при установке")
        script = Path(__file__).resolve()
        require(len(script.parents) >= 4 and script.parents[2].name == "versions"
                and script.parents[3].name == "proteus",
                "Выполните команду через установленный proteus")
        root = script.parents[3]
    require(not args.check or not args.archive, "Проверка обновлений выполняется без --archive")
    require(args.command != "rollback" or not (args.version or args.archive or args.check),
            "Используйте proteus rollback без параметров")
    require(not any(c in str(root) for c in "\n\r"), "Некорректный путь установки")
    if args.check:
        # Availability checks never download or activate a release.
        # The active symlink changes atomically and snapshots remain on disk.
        return install(args, root, None)
    root.mkdir(parents=True, exist_ok=True)
    with (root / ".install.lock").open("a") as lock:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            raise ValueError("Уже идёт обновление Proteus") from None
        with tempfile.TemporaryDirectory(dir=root, prefix=".install-") as temporary:
            install(args, root, Path(temporary))


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, KeyError, TypeError, EOFError, zlib.error, tarfile.TarError,
            subprocess.SubprocessError) as error:
        sys.exit("\n".join([f"Proteus · {error}", *getattr(error, "__notes__", ())]))
