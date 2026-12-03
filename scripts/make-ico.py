"""Builds a multi-size Windows .ico (PNG entries) from a square PNG using sips."""
import os, struct, subprocess, sys, tempfile

src, out = sys.argv[1], sys.argv[2]
sizes = [16, 20, 24, 32, 40, 48, 64, 128, 256]
images = []
with tempfile.TemporaryDirectory() as tmp:
    for size in sizes:
        path = os.path.join(tmp, f"{size}.png")
        subprocess.run(["sips", "-z", str(size), str(size), src, "--out", path],
                       check=True, capture_output=True)
        images.append((size, open(path, "rb").read()))
header = struct.pack("<HHH", 0, 1, len(images))
offset = 6 + 16 * len(images)
entries, blobs = b"", b""
for size, data in images:
    dim = 0 if size >= 256 else size
    entries += struct.pack("<BBBBHHII", dim, dim, 0, 0, 1, 32, len(data), offset + len(blobs))
    blobs += data
open(out, "wb").write(header + entries + blobs)
