#!/usr/bin/env python3
"""Run the client workspace gate, or an explicit headless package check."""
import os
import subprocess
import sys
import tempfile
from pathlib import Path
from sources import ROOT, resolve
from limits import limit
from check_licenses import check
from runtime_paths import require_extensions
from desktop_toolchain import prepare_desktop


HEADLESS_PACKAGES = {
    "proteus-client-common", "proteus-diff", "proteus-tabs", "proteus-codex-client",
    "proteus-terminal",
}
# These take a value but do not select packages, targets or tests.
BUILD_OUTPUT_OPTIONS = {"--target-dir", "--profile", "--color", "--message-format"}


# Cargo's flag-only reports do not alter selected packages, features or tests.
CARGO_REPORT_FLAGS = {"--timings", "--future-incompat-report"}


def short_package_tail(arg):
    """Find Cargo's -p after simple -q/-r/-v flags, without consuming its value."""
    if not arg.startswith("-"):
        return None
    cluster = arg[1:].lstrip("qrv")
    return cluster[1:] if cluster.startswith("p") else None


def headless_only(args):
    """Recognize a conservative subset of Cargo arguments, never libtest args.

    Unknown options and any broader/foreign selection retain the full gate.
    This is a package check, not a replacement for workspace qualification.
    """
    flags = {*CARGO_REPORT_FLAGS, "--lib", "--doc", "--no-run", "--no-fail-fast", "--locked",
             "--frozen", "--offline", "-q", "--quiet", "-v", "-vv", "--verbose",
             "-r", "--release"}
    valued = {"-j", "--jobs"} | BUILD_OUTPUT_OPTIONS
    packages = []
    filters = 0
    index = 0
    integration = False
    while index < len(args):
        arg = args[index]
        if arg == "--":
            break
        option, separator, value = arg.partition("=")
        short = short_package_tail(arg)
        package_value_follows = arg == "--package" or short == ""
        if package_value_follows or arg in valued:
            index += 1
            if index == len(args) or args[index].startswith("-") or not args[index]:
                return False
            if package_value_follows:
                packages.append(args[index])
        elif option == "--package" and separator:
            packages.append(value)
        elif option == "--test":
            if not separator:
                index += 1
                if index == len(args):
                    return False
                value = args[index]
            # Only a single literal target is proven here, not a Cargo glob
            # or a request to select several test executables.
            if integration or not value.isidentifier():
                return False
            integration = True
        elif short is not None:
            packages.append(short.removeprefix("="))
        elif arg in flags:
            pass
        elif option in valued and separator and value and not value.startswith("-"):
            pass
        elif arg.startswith("-j") and arg[2:].isdigit():
            pass
        elif not arg.startswith("-") and arg and not filters:
            filters += 1
        else:
            return False
        index += 1
    return bool(packages) and all(package in HEADLESS_PACKAGES for package in packages)


def runner_options(args):
    """Consume wrapper flags only before Cargo's libtest delimiter."""
    cargo, extensions, build = [], False, False
    boundary = args.index("--") if "--" in args else len(args)
    for arg in args[:boundary]:
        if arg == "--extensions":
            extensions = True
        elif arg == "--build-extensions":
            extensions, build = True, True
        else:
            cargo.append(arg)
    return cargo + args[boundary:], extensions, build


CONFORMANCE = "declarative::protocol::tests::shipped_processes_conform_to_the_public_ui_protocol"


def conformance_args(args):
    """Run only wire conformance after an unfiltered default workspace gate.

    Explicit Cargo scopes and libtest arguments remain entirely caller-owned.
    The default release gate reuses its built Native target for this one test.
    """
    build_flags = {*CARGO_REPORT_FLAGS, "-r", "--release", "--locked", "--offline", "--frozen", "-q", "--quiet",
                   "-v", "-vv", "--verbose"}
    arguments = iter(args)
    for arg in arguments:
        if arg in build_flags:
            continue
        option, separator, value = arg.partition("=")
        if option in BUILD_OUTPUT_OPTIONS:
            # These configure the build/output, not the selected tests. Forward
            # the original args to both invocations; Cargo validates the value.
            if not separator:
                value = next(arguments, "")
            if not value or value.startswith("-"):
                return None
            continue
        jobs = value
        if option in ("-j", "--jobs"):
            if not separator:
                jobs = next(arguments, "")
        elif arg.startswith("-j"):
            jobs = arg[2:]
        else:
            return None
        # Cargo also accepts "default" and signed nonzero job counts. These
        # change parallelism, never the set of tests selected.
        if jobs == "default":
            continue
        digits = jobs[1:] if jobs.startswith(("+", "-")) else jobs
        if not digits.isascii() or not digits.isdecimal() or not digits.lstrip("0"):
            return None
    return [*args, "-p", "proteus-native", "--bin", "proteus-native",
            CONFORMANCE, "--", "--ignored", "--exact"]


def explicit_selection(args):
    """Cargo owns package/manifest selection; never widen an explicit request."""
    before = args[:args.index("--")] if "--" in args else args
    # Cargo accepts clusters such as -vp and -rqp=package: q/r/v take no value.
    return any(arg in ("--package", "--workspace", "--all", "--manifest-path")
               or arg.startswith(("--package=", "--manifest-path="))
               or short_package_tail(arg) is not None
               for arg in before)


def main(args):
    # Cargo help runs no tests; it does not need licenses, Zig or a build scope.
    if len(args) == 1 and args[0] in ("-h", "--help"):
        return subprocess.call(["cargo", "test", args[0]], cwd=ROOT)
    args, extensions_enabled, build_extensions = runner_options(args)
    conformance = conformance_args(args) if extensions_enabled else None
    limit()
    env = os.environ.copy()
    env.pop("PROTEUS_TEST_WIRE_COMPLETED", None)
    headless = headless_only(args)
    env.setdefault("RUST_TEST_THREADS", "4")
    problems = check(ROOT)
    if problems:
        raise SystemExit("\n".join(problems))
    if extensions_enabled:
        extensions = resolve("extensions")
        problems = check(extensions)
        if problems:
            raise SystemExit("\n".join(problems))
        if build_extensions:
            subprocess.run([sys.executable, str(extensions / "package.py"), "--dev"], check=True, env=env)
        # The default wire check always targets this Desktop checkout. Explicit
        # scopes may test another manifest, so keep their ready-file check only.
        require_extensions(
            extensions / "packages",
            hint="Prepare extensions explicitly: python3 scripts/test.py --build-extensions.",
            path=env.get("PATH"), native=ROOT if conformance is not None else None,
        )
        env["PROTEUS_TEST_EXTENSIONS_SOURCE"] = str(extensions)
        env["PROTEUS_EXTENSIONS_DIR"] = str(extensions / "packages")
    if headless:
        print("Targeted headless package check; not the client workspace gate.", file=sys.stderr)
    else:
        env = prepare_desktop(ROOT, args, env)
    selection = [] if explicit_selection(args) else ["--workspace"]
    cargo_args = args[:args.index("--")] if "--" in args else args
    command = ["cargo", "test"] if "--locked" in cargo_args else ["cargo", "test", "--locked"]
    result = subprocess.call([*command, *selection, *args], cwd=ROOT, env=env)
    if result == 0 and conformance is not None:
        # libtest exits successfully even if a moved/renamed exact filter ran
        # zero tests. Only the completed wire test may confirm this gate.
        with tempfile.TemporaryDirectory(prefix="proteus-wire-test-") as temporary:
            marker = Path(temporary) / "passed"
            wire_env = {**env, "PROTEUS_TEST_WIRE_COMPLETED": str(marker)}
            status = subprocess.call([*command, *conformance], cwd=ROOT, env=wire_env)
            if status or marker.is_file():
                return status
            print(f"Extension wire test did not complete: {CONFORMANCE}", file=sys.stderr)
            return 1
    return result


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
