#!/usr/bin/env python3
"""Pack a virtual environment as a tar.gz for a compatible host.

Create the environment with `uv venv --relocatable` before installing packages.
The host still needs the interpreter referenced by the environment. The archive
preserves symlinks and Unix modes.
"""

import os
import struct
import subprocess
import sys
import tempfile
import zlib
from argparse import ArgumentParser
from collections import deque
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from typing import IO

BLOCK_SIZE = 512 * 1024
WINDOW_SIZE = 1 << zlib.MAX_WBITS


def compress_block(block: bytes, previous: bytes) -> bytes:
    # Each worker starts with the same 32 KiB history that a sequential reader sees.
    stream = zlib.compressobj(level=6, wbits=-zlib.MAX_WBITS, zdict=previous)
    return stream.compress(block) + stream.flush(zlib.Z_SYNC_FLUSH)


def compress(source: IO[bytes], destination: IO[bytes], workers: int) -> None:
    # Write a single gzip member (RFC 1952). Sync flush aligns each block to a byte
    # boundary so independent workers can share one ordered DEFLATE stream.
    destination.write(struct.pack("<BBBBIBB", 0x1F, 0x8B, 8, 0, 0, 0, 255))
    checksum = size = 0
    history = b""
    pending = deque()
    with ThreadPoolExecutor(max_workers=workers) as pool:
        while block := source.read(BLOCK_SIZE):
            pending.append(pool.submit(compress_block, block, history))
            checksum = zlib.crc32(block, checksum)
            size += len(block)
            history = block[-WINDOW_SIZE:]
            # Bound memory when an early block takes longer than its neighbors.
            if len(pending) == 2 * workers:
                destination.write(pending.popleft().result())
        destination.writelines(part.result() for part in pending)
    # Only the last DEFLATE block can have its final bit set.
    destination.write(zlib.compressobj(wbits=-zlib.MAX_WBITS).flush())
    destination.write(struct.pack("<II", checksum, size % (1 << 32)))


def pack(environment: Path, destination: Path, workers: int) -> None:
    environment = environment.resolve(strict=True)
    config = (environment / "pyvenv.cfg").read_text(encoding="utf-8")
    if "relocatable = true" not in config.splitlines():
        print("Warning: scripts may still refer to the original path.", file=sys.stderr)
    parent = destination.parent.resolve(strict=True)
    # Compare identities to catch path aliases on case-insensitive volumes.
    if any(path.samefile(environment) for path in (parent, *parent.parents)):
        raise ValueError("Choose an archive path outside the environment")
    if destination.exists() or destination.is_symlink():
        raise FileExistsError(f"Refusing to overwrite {destination}")

    command = ["tar", "-cf", "-"]
    if sys.platform == "darwin":
        command.extend(["--no-mac-metadata", "--no-xattrs", "--no-acls", "--no-fflags"])
    command.extend(["-C", str(environment.parent), "--", f"./{environment.name}"])

    with tempfile.NamedTemporaryFile(dir=parent) as output:
        with subprocess.Popen(command, stdout=subprocess.PIPE) as archive:
            assert archive.stdout is not None
            with archive.stdout:
                compress(archive.stdout, output.file, workers)
            if archive.wait():
                raise subprocess.CalledProcessError(archive.returncode, command)
        output.flush()
        # A hardlink publishes the completed file only if the destination is still free.
        os.link(output.name, destination)


def main() -> None:
    parser = ArgumentParser(description=__doc__)
    parser.add_argument("environment", type=Path)
    parser.add_argument("destination", type=Path)
    parser.add_argument(
        "--workers", type=int, default=4, help="gzip workers (default 4)"
    )
    args = parser.parse_args()
    if args.workers < 1:
        parser.error("--workers must be positive")
    try:
        pack(args.environment, args.destination, args.workers)
    except (OSError, ValueError, zlib.error, subprocess.CalledProcessError) as error:
        parser.error(str(error))


if __name__ == "__main__":
    main()
