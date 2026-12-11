"""Desktop's read/build contract with the extensions source checkout."""
import subprocess
import sys


def source_packages(checkout):
    return checkout / "packages"


def build_dev_packages(checkout, env):
    subprocess.run([sys.executable, str(checkout / "package.py"), "--dev"], check=True, env=env)
    return source_packages(checkout)
