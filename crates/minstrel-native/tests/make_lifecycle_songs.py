#!/usr/bin/env python3
"""Makes the songs linux_android_lifecycle.rs reads, all from one pinned song (Three Tempos).

    python3 make_lifecycle_songs.py <three-tempos.sasplay> <new folder>
    MINSTREL_ANDROID_MATRIX_INPUTS=<new folder>/index.json MINSTREL_VARIABLE_ARCHIVE=<three-tempos.sasplay> \
        cargo test -p minstrel-native --features prototype-songs --test linux_android_lifecycle

The first index of these songs is lost, so what makes each one refusable is read from its label: the test asks only
that `explicit` plays and that the others are refused.
"""

import hashlib
import json
import sys
import zipfile
from pathlib import Path

PINNED = "2ecaf5ac3f511e742a90bbcc6055851281edbf19aeee76ecf22b5a02b18a465e"


def main(source, folder):
    if hashlib.sha256(Path(source).read_bytes()).hexdigest() != PINNED:
        sys.exit("the song is not the pinned Three Tempos")
    folder = Path(folder).resolve()
    folder.mkdir()
    with zipfile.ZipFile(source) as archive:
        members = [(info, archive.read(info)) for info in archive.infolist()]
    manifest = json.loads(next(data for info, data in members if info.filename == "manifest.json"))
    older = {**manifest, "contractVersion": "0.1.0-draft"}
    no_timebase = lambda value: {key: item for key, item in value.items() if key != "timebase"}
    songs = {
        "explicit": manifest,
        "legacy": older,
        "future": {**manifest, "contractVersion": "99.0.0"},
        "missing": no_timebase(older),
        "explicit_missing": no_timebase(manifest),
    }
    index = {}
    for label, changed in songs.items():
        path = folder / f"{label}.sasplay"
        with zipfile.ZipFile(path, "w", zipfile.ZIP_STORED) as out:
            for info, data in members:
                entry = zipfile.ZipInfo(info.filename, (1980, 1, 1, 0, 0, 0))
                entry.create_system, entry.external_attr = info.create_system, info.external_attr
                if info.filename == "manifest.json":
                    data = json.dumps(changed, indent=2, sort_keys=True)
                out.writestr(entry, data)
        data = path.read_bytes()
        index[label] = {"path": str(path), "bytes": len(data), "sha256": hashlib.sha256(data).hexdigest()}
    (folder / "index.json").write_text(json.dumps(index, indent=1) + "\n")


if __name__ == "__main__":
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    main(*sys.argv[1:])
