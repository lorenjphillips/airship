"""`python -m airship`, the zipapp entry, and `python path/to/airship/__main__.py`."""

import os
import sys

if not __package__:
    # Run as a plain script (paths.self_argv() in a source checkout): make the package importable.
    sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))

from airship.cli.main import main  # noqa: E402

if __name__ == "__main__":
    sys.exit(main())
