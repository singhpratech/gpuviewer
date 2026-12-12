#!/usr/bin/env python3
"""List the files (and Requires) inside an .rpm — stdlib only, no `rpm` binary needed.

    python3 tools/rpm-ls.py <file.rpm>            # one installed path per line
    python3 tools/rpm-ls.py --requires <file.rpm> # the package's Requires names
    python3 tools/rpm-ls.py --compressor <file.rpm>  # the payload compressor (zstd, xz, gzip)
    python3 tools/rpm-ls.py --payload <file.rpm>  # the raw (compressed) cpio payload, to stdout

Why: neither the dev boxes nor the GitHub ubuntu runners are guaranteed to have `rpm`,
and tools/verify-release-assets.sh must prove the .rpm carries all three binaries without
an apt round-trip. Reads only the RPM header (lead -> signature header -> main header);
the payload is never decompressed here. --payload hands it to a decompressor + cpio so
tools/smoke-release-assets.sh can RUN the rpm's binaries without `rpm2cpio`. Format: https://rpm-software-management.github.io/rpm/manual/format.html
"""

import struct
import sys

HEADER_MAGIC = b"\x8e\xad\xe8\x01"
TAG_DIRINDEXES = 1116
TAG_BASENAMES = 1117
TAG_DIRNAMES = 1118
TAG_REQUIRENAME = 1049
TAG_PAYLOADCOMPRESSOR = 1125
TYPE_STRING = 6
TYPE_INT32 = 4
TYPE_STRING_ARRAY = 8


def read_header(buf, off):
    """Parse one header structure at `off`; return ({tag: value}, offset just past it)."""
    if buf[off : off + 4] != HEADER_MAGIC:
        raise ValueError(f"no RPM header magic at offset {off}")
    nindex, hsize = struct.unpack(">II", buf[off + 8 : off + 16])
    index = off + 16
    store = index + 16 * nindex
    tags = {}
    for i in range(nindex):
        tag, typ, doff, count = struct.unpack(">iiii", buf[index + 16 * i : index + 16 * (i + 1)])
        p = store + doff
        if typ == TYPE_STRING:
            end = buf.index(b"\x00", p)
            tags[tag] = buf[p:end].decode("utf-8", "replace")
        elif typ == TYPE_INT32:
            tags[tag] = list(struct.unpack(f">{count}i", buf[p : p + 4 * count]))
        elif typ == TYPE_STRING_ARRAY:
            out = []
            for _ in range(count):
                end = buf.index(b"\x00", p)
                out.append(buf[p:end].decode("utf-8", "replace"))
                p = end + 1
            tags[tag] = out
    return tags, store + hsize


def parse_with_payload(path):
    """The main header's tags and the payload offset (just past the main header)."""
    with open(path, "rb") as f:
        buf = f.read()
    if buf[:4] != b"\xed\xab\xee\xdb":
        raise ValueError(f"{path}: not an RPM (bad lead magic)")
    _sig, end = read_header(buf, 96)
    end += (8 - end % 8) % 8  # the signature header is padded to an 8-byte boundary
    main, payload = read_header(buf, end)
    return main, buf[payload:]


def parse(path):
    return parse_with_payload(path)[0]


def files(tags):
    dirs = tags.get(TAG_DIRNAMES, [])
    return [dirs[i] + b for i, b in zip(tags.get(TAG_DIRINDEXES, []), tags.get(TAG_BASENAMES, []))]


def main(argv):
    if len(argv) == 3 and argv[1] == "--compressor":
        print(parse(argv[2]).get(TAG_PAYLOADCOMPRESSOR, "gzip"))
        return 0
    if len(argv) == 3 and argv[1] == "--payload":
        sys.stdout.buffer.write(parse_with_payload(argv[2])[1])
        return 0
    if len(argv) == 3 and argv[1] == "--requires":
        for r in sorted(set(parse(argv[2]).get(TAG_REQUIRENAME, []))):
            print(r)
        return 0
    if len(argv) != 2:
        print("usage: rpm-ls.py [--requires|--compressor|--payload] <file.rpm>", file=sys.stderr)
        return 2
    for p in files(parse(argv[1])):
        print(p)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
