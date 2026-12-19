"""Check a freshly scaffolded game. Pass --runs 3 to time edits after warm-up.

Run with Python 3.10+ and a built bevy-ai-mcp executable. Only the temporary
game is edited. Set CARGO_TARGET_DIR to reuse an existing build cache.
"""

import argparse
import json
import os
from pathlib import Path
import shutil
from statistics import median
import subprocess
import tempfile
from time import perf_counter


ROOT = Path(__file__).resolve().parents[2]
GAME = "starter_bench"
LOGIC = GAME + "_gameplay"


def graph(game, selection, features, tests=True):
    edges = "normal,build,dev" if tests else "normal,build"
    options = ["--features", features] if features else []
    output = subprocess.check_output(
        ["cargo", "tree", *selection, *options, "--edges", edges,
         "--prefix", "none", "--format", "{p}|{f}"],
        cwd=game, encoding="utf-8",
    )
    packages = {}
    for line in output.splitlines():
        if not line.strip():
            continue
        package, flags = line.rsplit("|", 1)
        key = tuple(package.split()[:2])
        packages.setdefault(key, set()).update(filter(None, flags.removesuffix(" (*)").split(",")))
    return packages


def time_edits(game, package, features, runs):
    source = game / ("gameplay" if package == LOGIC else "") / "src/lib.rs"
    original = source.read_bytes()
    command = ["cargo", "test", "--locked", "-p", package, "--features", features, "--lib", "-q"]
    subprocess.run(command, cwd=game, check=True, stdout=subprocess.DEVNULL)
    times = []
    for trial in range(runs):
        # The same small test edit in each workflow forces a new test executable.
        edit = f"\n#[test] fn edit_probe() {{ assert_eq!(std::hint::black_box({trial}), {trial}); }}\n"
        source.write_bytes(original + edit.encode())
        start = perf_counter()
        subprocess.run(command, cwd=game, check=True, stdout=subprocess.DEVNULL)
        times.append(perf_counter() - start)
    print(f"  median edit-to-test {median(times):.3f}s over {runs} runs", flush=True)
    source.write_bytes(original)


def check(game, runs):
    shipping = graph(game, ["-p", GAME], None, tests=False)
    if any(name == "bevy_ai_harness" for name, _ in shipping):
        raise SystemExit("The development harness leaked into the shipping game")
    visual = graph(game, ["-p", GAME], "dev", tests=False)
    tests = graph(game, ["--workspace"], "dev")
    for key in visual.keys() & tests.keys():
        if visual[key] != tests[key]:
            raise SystemExit(f"Game and workspace tests disagree on {key} features")

    graphics = {"bevy_render", "bevy_winit", "bevy_window", "wgpu"}
    for name, package, features in [
        ("gameplay", LOGIC, "dev"),
        ("audio", LOGIC, "dev,bevy/audio"),
        ("visual", GAME, "dev"),
    ]:
        packages = graph(game, ["-p", package], features)
        names = {pkg for pkg, _ in packages}
        if "bevy_ai_harness" not in names:
            raise SystemExit(f"{name} is missing the test harness")
        if package == LOGIC and names & (graphics | {"bevy_remote"}):
            raise SystemExit(f"{name} pulled in graphics or remote tooling")
        if package == GAME and not graphics <= names:
            raise SystemExit("Visual build is missing its window or renderer")
        audio_expected = name in ("audio", "visual")
        if ("bevy_audio" in names) != audio_expected:
            raise SystemExit(f"Unexpected audio selection in {name}")
        print(f"{name} selects {len(packages)} packages including the game code", flush=True)
        if runs:
            time_edits(game, package, features, runs)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    exe = "bevy-ai-mcp.exe" if os.name == "nt" else "bevy-ai-mcp"
    parser.add_argument("--mcp", default=shutil.which(exe) or ROOT / "target/release" / exe)
    parser.add_argument("--runs", type=int, default=0, help="timed edits per workflow")
    args = parser.parse_args()
    if args.runs < 0:
        parser.error("--runs must be nonnegative")
    with tempfile.TemporaryDirectory(prefix="bevy-starter-") as tmp:
        game = Path(tmp) / GAME
        params = {"name": GAME, "bevy_path": str(ROOT), "target_dir": str(game), "git_init": False}
        subprocess.run([args.mcp, "call", "bevy_new_game", json.dumps(params)],
                       check=True, stdout=subprocess.DEVNULL)
        check(game, args.runs)


if __name__ == "__main__":
    main()
