"""Benchmark the Windows command-line paths on a shared, deterministic corpus."""

import argparse
import hashlib
import json
import platform
import random
import statistics
import subprocess
import sys
import tempfile
import time
import zipfile
import zlib
from pathlib import Path


SEED = 9411
MIB = 1024**2
PLUME = "PlumeZip"
SEVEN = "7-Zip"
BANDI = "Bandizip"


def generate(root, quick):
    # Keep the draw order stable to reproduce the original four workloads.
    rng = random.Random(SEED)

    def content(kib):
        block = b"".join(
            b"2026-11-21T08:34:12.953Z  INFO  read local chunk id="
            + rng.randbytes(10).hex().encode()
            + b" user=" + str(rng.randrange(500)).encode() + b"\tstatus=ok\n"
            for _ in range(750)
        )
        n = kib * 1024
        return (block * ((n + len(block) - 1) // len(block)))[:n]

    bulk = root / "bulk"
    bulk.mkdir()
    with (bulk / "session.log").open("wb") as stream:
        for _ in range(16 if quick else 2048):
            stream.write(content(64))
    many = root / "many"
    for k in range(2 if quick else 20):
        folder = many / f"dir_{k:02d}"
        folder.mkdir(parents=True)
        for n in range(10 if quick else 100):
            prefix = rng.randbytes(16).hex().encode()
            row = prefix + b"entry name=table action=read port=0904\r\n"
            (folder / f"{n:03d}.txt").write_bytes((row + content(4))[:4096])
    mixed = root / "mixed"
    mixed.mkdir()
    for k in range(4 if quick else 64):
        with (mixed / f"{k:03d}.dat").open("wb") as stream:
            for _ in range(2 if quick else 16):
                stream.write(content(64))
                stream.write(rng.randbytes(65536))


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def manifest(folder):
    return {
        f.relative_to(folder).as_posix(): digest(f)
        for f in folder.rglob("*") if f.is_file()
    }


def run(args, cwd):
    start = time.perf_counter_ns()
    proc = subprocess.run(
        args, cwd=cwd, stdin=subprocess.DEVNULL,
        stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, timeout=600,
    )
    elapsed = time.perf_counter_ns() - start
    if proc.returncode:
        msg = proc.stderr.decode("utf-8", "replace")[-1000:]
        raise RuntimeError(f"{args[0].name} returned {proc.returncode}. {msg}")
    return elapsed


def pack(tools, name, src, archive):
    ext = archive.suffix[1:]
    args = {
        PLUME: ["c", archive, src],
        SEVEN: ["a", "-y", f"-t{ext}", "-mx=5", archive, src],
        BANDI: ["c", "-y", "-l:5", "-fmt:" + ext, archive, src],
    }
    return run([tools[name], *args[name]], src.parent)


def extract(tools, name, archive, dest):
    dest.mkdir()
    args = {
        PLUME: ["x", archive, "-o", dest],
        SEVEN: ["x", "-y", "-o" + str(dest), archive],
        BANDI: ["x", "-y", "-o:" + str(dest), archive],
    }
    return run([tools[name], *args[name]], archive.parent)


def measure_case(root, tools, case, fmt, do_pack, rounds):
    src = root / case
    expected = {f"{case}/{rel}": sha for rel, sha in manifest(src).items()}
    raw_bytes = sum((root / rel).stat().st_size for rel in expected)
    shared = root / f"reference-{case}.{fmt}"
    reader = SEVEN if SEVEN in tools else next(iter(tools))
    if fmt == "zip":
        creator = "Python zipfile, Deflate 6"
        with zipfile.ZipFile(shared, "w", zipfile.ZIP_DEFLATED, compresslevel=6) as z:
            for rel in sorted(expected):
                z.write(root / rel, rel)
    else:
        creator = reader
        pack(tools, creator, src, shared)

    results = {
        "case": case, "format": fmt, "input_bytes": raw_bytes,
        "files": len(expected), "reference_creator": creator,
        "reference_bytes": shared.stat().st_size,
        "input_manifest_sha256": hashlib.sha256(
            json.dumps(expected, sort_keys=True).encode()
        ).hexdigest(),
    }

    for op in (["extract", "pack"] if do_pack else ["extract"]):
        data = {name: {"time_ns": [], "archive_bytes": []} for name in tools}
        names = list(tools)
        for i in range(rounds + 1):
            # Rotate first place. In three measured rounds, three programs
            # each run first, second and last exactly once.
            shift = i % len(names)
            for name in names[shift:] + names[:shift]:
                with tempfile.TemporaryDirectory(dir=root) as tmp:
                    dest = Path(tmp) / "out"
                    if op == "pack":
                        archive = Path(tmp) / f"payload.{fmt}"
                        elapsed = pack(tools, name, src, archive)
                        extract(tools, reader, archive, dest)  # outside timer
                    else:
                        archive = shared
                        elapsed = extract(tools, name, archive, dest)
                    if manifest(dest) != expected:
                        raise RuntimeError(f"{case}.{fmt} {name} {op}: file or SHA-256 mismatch")
                    if i:
                        data[name]["time_ns"].append(elapsed)
                        data[name]["archive_bytes"].append(archive.stat().st_size)
                    label = f"{i}/{rounds}" if i else "warmup"
                    print(f"{case}.{fmt} {op} {name} {label}: {elapsed/1e6:.2f} ms", flush=True)
        for item in data.values():
            median = statistics.median(item["time_ns"])
            item["median_ms"] = round(median / 1e6, 3)
            item["mib_per_s"] = round(raw_bytes * 1e9 / (MIB * median), 2)
        results[op] = data
    return results


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--plume", type=Path, help="Path to PlumeZip.exe")
    parser.add_argument("--seven", type=Path, help="Path to 7z.exe")
    parser.add_argument("--bandizip", type=Path, help="Path to bz.exe (console)")
    parser.add_argument("--output", type=Path, help="New file for JSON results")
    parser.add_argument("--temp-dir", type=Path, help="Parent of temporary data")
    parser.add_argument("--rounds", type=int, help="Timed repetitions per tool, default 3")
    parser.add_argument("--quick", action="store_true", help="Small smoke test, default 1 round")
    args = parser.parse_args()
    tools = {}
    for name, path in [(PLUME, args.plume), (SEVEN, args.seven), (BANDI, args.bandizip)]:
        if path is not None:
            if not path.is_file():
                parser.error(f"No executable found at {path}")
            tools[name] = path.resolve()
    if not tools:
        parser.error("Provide at least one of --plume, --seven or --bandizip.")
    if args.output and (args.output.exists() or not args.output.parent.is_dir()):
        parser.error("--output must be a new file in an existing directory.")
    if args.rounds is not None and args.rounds < 1:
        parser.error("--rounds must be positive.")
    rounds = args.rounds or (1 if args.quick else 3)
    report = {
        "profile": "quick" if args.quick else "full",
        "seed": SEED, "warmup": 1, "rounds": rounds,
        "python": platform.python_version(), "zlib": zlib.ZLIB_RUNTIME_VERSION,
        "os": f"{platform.system()} {platform.version()} {platform.machine()}",
        "executable_sha256": {name: digest(path) for name, path in tools.items()},
        "verified_by": "relative file paths and SHA-256 of each extracted file",
        "cases": [],
    }
    with tempfile.TemporaryDirectory(prefix="plume-bench-", dir=args.temp_dir) as scratch:
        root = Path(scratch).resolve()
        generate(root, args.quick)
        for case, fmt, do_pack in [
            ("mixed", "zip", True), ("many", "zip", True),
            ("bulk", "zip", False), ("bulk", "7z", True),
        ]:
            report["cases"].append(measure_case(root, tools, case, fmt, do_pack, rounds))
    if args.output:
        with args.output.open("x", encoding="utf-8") as stream:
            json.dump(report, stream, indent=2)
            stream.write("\n")
    print("\nMedian elapsed time in ms")
    print("| Workload | " + " | ".join(tools) + " |")
    print("|:---|" + "---:|" * len(tools))
    for case in report["cases"]:
        for op in ("extract", "pack"):
            if op in case:
                values = [str(case[op][name]["median_ms"]) for name in tools]
                print(f"| {case['case']}.{case['format']} {op} | " + " | ".join(values) + " |")


if __name__ == "__main__":
    try:
        main()
    except (OSError, RuntimeError, subprocess.TimeoutExpired) as exc:
        sys.exit(str(exc))
