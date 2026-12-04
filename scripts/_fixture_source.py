"""Cache code only, never module state, for immutable Python test sources."""
from functools import cache
from importlib.machinery import SourceFileLoader


@cache
def fixture_code(path):
    loader = SourceFileLoader("_fixture", str(path))
    return loader.get_code(loader.name)
