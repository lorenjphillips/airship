"""Checkpointed resolve lane runner."""
import importlib.util
from pathlib import Path
_spec = importlib.util.spec_from_file_location("_lib", Path(__file__).with_name("_lib.py"))
_lib = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(_lib)
if __name__ == "__main__":
    _lib._runner("resolve")
