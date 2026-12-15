"""Desktop's read/build contract with the extensions source checkout."""
import subprocess
import sys

PACKAGES_SUBDIR = "packages"


def build_dev_packages(checkout, env):
    subprocess.run([sys.executable, str(checkout / "package.py"), "--dev"], check=True, env=env)
    return checkout / PACKAGES_SUBDIR
