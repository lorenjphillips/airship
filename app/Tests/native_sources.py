"""Production source slices shared by standalone native regression harnesses."""
from pathlib import Path

APP = Path(__file__).resolve().parents[1]


def activity_labels(directory):
    """Use production status labels without pulling SwiftUI rendering into this harness."""
    source = (APP / "Sources/Airship/Activity.swift").read_text()
    labels = source[source.index("enum Activity:"):source.index("    /// The mark's colour")]
    target = Path(directory) / "ActivityLabels.swift"
    target.write_text(labels + "}\n")
    return target

