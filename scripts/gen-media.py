#!/usr/bin/env python3
"""Regenerate the office media from a release `snapshot` build: the README's
committed images and the site's CI-rendered demos.

Single source of truth for BOTH surfaces' render media. Every render job lives
in scripts/media.json; this driver builds the binary once and runs each job,
writing to docs/images/ and/or site/public/demos/ per the job's `targets`.
Theme/weather lists are read from site/src/{themes,weather}.json (`@themes.json`
/ `@weather.json` refs) so they are never duplicated.

  just gen-media           # regenerate everything
  just gen-media --only docs   # docs/images/ only
  just gen-media-check     # → gen-media.py --check --only docs (evidence on a PR)

--check renders to a temp dir and pixel-diffs every committed PNG of the
selected targets (scripts/compare-screenshots.py); video clips (.mp4/.webm) and the animated
demo.gif are presence-checked only, since ffmpeg/gifsicle output is not
byte-stable across versions. Exits non-zero on any drift.

Requires Pillow (`just gen-media` provisions it) + ffmpeg + gifsicle (mise.toml
declares both) for a full run (`--check` needs neither).
"""

import argparse
import json
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

from PIL import Image, ImageDraw

ROOT = Path(__file__).resolve().parent.parent
SNAP = ROOT / "target/release/examples/snapshot"
SITE_SRC = ROOT / "site/src"
MANIFEST = ROOT / "scripts/media.json"
COMPARE = ROOT / "scripts/compare-screenshots.py"

TARGET_DIRS = {
    "docs": ROOT / "docs/images",
    "site": ROOT / "site/public/demos",
}
# Outside the temp dir so --check's diff overlays survive for REVIEW.md's
# Render and look.
DIFF_DIR = ROOT / "target/gen-check-diff"
# --check must REGENERATE the proof posters (pixel-gated stills) but skip the
# video encodes (presence-gated, non-byte-stable) — handlers read this flag.
CHECK_MODE = False
# The project's first real (live-agent) capture, kept on purpose though nothing
# renders or links it: committed but not generated here, so --check never compares it.
NOT_GENERATED = {"screenshot-real.png"}
# The snapshot's `--frames-dir` naming (its `FrameSink::Pngs`).
FRAME_PATTERN = "f%04d.png"
# A job's `look` (the TUI's `--look` names), as the snapshot's flags.
LOOK_ARGS = {"classic": [], "cutaway": ["--pixel", "cutaway"]}
# The look a job renders in unless it names one: the site's own live office.
DEFAULT_LOOK = "cutaway"


def job_look(job):
    return job.get("look", DEFAULT_LOOK)


def build_once():
    """cargo no-ops when fresh; a stale binary silently renders outdated art."""
    subprocess.run(
        ["cargo", "build", "--release", "--example", "snapshot"], cwd=ROOT, check=True
    )


def expand_ref(ref):
    return json.loads((SITE_SRC / ref[1:]).read_text(encoding="utf-8"))


def snap(
    out_path,
    *,
    cols,
    rows,
    hour,
    day=None,
    theme=None,
    weather=None,
    look=DEFAULT_LOOK,
    extra=(),
    gif=None,
    frames_dir=None,
):
    cmd = [str(SNAP), "--cols", str(cols), "--rows", str(rows), "--now-hour", str(hour)]
    cmd += LOOK_ARGS[look]
    if day is not None:
        cmd += ["--now-day", str(day)]
    if theme is not None:
        cmd += ["--theme", theme]
    if weather is not None:
        cmd += ["--weather", weather]
    if gif is not None:
        cmd += [
            "--gif",
            "--gif-duration",
            str(gif["duration"]),
            "--gif-fps",
            str(gif["fps"]),
        ]
    cmd += list(extra)
    cmd += (
        ["--frames-dir", str(frames_dir)] if frames_dir is not None else [str(out_path)]
    )
    subprocess.run(cmd, check=True, stdout=subprocess.DEVNULL)


def ffmpeg(*args):
    subprocess.run(["ffmpeg", "-loglevel", "error", "-y", *args], check=True)


def run_render(job, out_dirs, work, intermediates):
    if "frames" in job:
        for f in job["frames"]:
            for d in out_dirs:
                snap(
                    d / f"{f['name']}.png",
                    cols=job["cols"],
                    rows=job["rows"],
                    hour=f["hour"],
                    day=job.get("day"),
                    theme=f.get("theme"),
                    weather=f.get("weather"),
                    look=job_look(job),
                )
        return

    raw = work / f"{job['id']}_raw.png"
    snap(
        raw,
        cols=job["cols"],
        rows=job["rows"],
        hour=job["hour"],
        day=job.get("day"),
        theme=job.get("theme"),
        weather=job.get("weather"),
        look=job_look(job),
        extra=job.get("extra", ()),
    )
    intermediates[job["id"]] = raw  # crops read the render
    for d in out_dirs:
        shutil.copyfile(raw, d / f"{job['id']}.png")


def crop_box(img, spec, job_id):
    """`img` cropped to `spec` ("W:H:X:Y"); a box past the image edge exits,
    where Pillow would pad it with black."""
    w, h, x, y = map(int, spec.split(":"))
    if x < 0 or y < 0 or x + w > img.width or y + h > img.height:
        sys.exit(
            f"gen-media: job '{job_id}' crop {spec} falls outside its "
            f"{img.width}x{img.height} source"
        )
    return img.crop((x, y, x + w, y + h))


def run_crop(job, out_dirs, work, intermediates):
    src = intermediates[job["from"]]
    with Image.open(src) as im:
        img = im.convert("RGB")
    for key, spec in job["crops"].items():
        out = crop_box(img, spec, job["id"])
        for d in out_dirs:
            out.save(d / f"{job['id']}_{key}.png")


def run_composite(job, out_dirs, work, intermediates):
    """One diagonal band per value of `axis` (`theme` unless named) that
    `over` lists, an `@` ref's ids or the list itself; the job sets the rest."""
    over = job["over"]
    values = [x["id"] for x in expand_ref(over)] if isinstance(over, str) else over
    axis = job.get("axis", "theme")
    inputs = {"theme": job.get("theme"), "look": job_look(job)}
    slant = job["slant"]
    paths = []
    for i, value in enumerate(values):
        p = work / f"{job['id']}_{i}.png"
        snap(
            p,
            cols=job["cols"],
            rows=job["rows"],
            hour=job["hour"],
            day=job.get("day"),
            **{**inputs, axis: value},
        )
        paths.append(p)

    with Image.open(paths[0]) as im:
        comp = im.convert("RGB")
    w, h = comp.size
    n = len(values)
    half = h / 2
    far = w + abs(slant) * h + 10

    def boundary(k, y):  # x of the k-th band boundary at row y (centre-anchored)
        return k * w / n + slant * (y - half)

    for i in range(n):
        with Image.open(paths[i]) as src:
            im = src.convert("RGB")
        lt = -far if i == 0 else boundary(i, 0)
        lb = -far if i == 0 else boundary(i, h)
        rt = far if i == n - 1 else boundary(i + 1, 0)
        rb = far if i == n - 1 else boundary(i + 1, h)
        mask = Image.new("L", (w, h), 0)
        ImageDraw.Draw(mask).polygon([(lt, 0), (rt, 0), (rb, h), (lb, h)], fill=255)
        comp.paste(im, (0, 0), mask)
    for d in out_dirs:
        comp.save(d / f"{job['id']}.png")


def run_gif(job, out_dirs, work, intermediates):
    """The job's `segments` (each an `hour`, a `duration` and maybe a
    `weather`), cut one after another. Each pre-rolls the ones before it, so
    the office walks on through the cut while the clock jumps."""
    parts = []
    warmup = 0
    for i, seg in enumerate(job["segments"]):
        part = work / f"{job['id']}_{i}.gif"
        snap(
            part,
            cols=job["cols"],
            rows=job["rows"],
            hour=seg["hour"],
            day=job.get("day"),
            theme=job.get("theme"),
            weather=seg.get("weather"),
            look=job_look(job),
            extra=["--warmup-secs", str(warmup)] if warmup else [],
            gif={"duration": seg["duration"], "fps": job["fps"]},
        )
        parts.append(str(part))
        warmup += seg["duration"]
    for d in out_dirs:
        # NOT --lossy: it breaks gifsicle's inter-frame diff and ships a bigger file.
        subprocess.run(
            ["gifsicle", "-O3", "--colors", str(job["colors"]), *parts]
            + ["-o", str(d / f"{job['id']}.gif")],
            check=True,
        )


# x264 rejects an odd width or height at 4:2:0
# (https://code.videolan.org/videolan/x264/-/blob/b35605ace3ddf7c1a5d67a2eb553f034aef41d55/encoder/encoder.c#L514-532).
# `neighbor` keeps the art's hard pixel edges, where swscale's default is
# bicubic; it is set in `flags`, which ffmpeg-scaler deprecates for `scaler`
# (https://github.com/FFmpeg/FFmpeg/blob/n9.0/doc/scaler.texi#L55-L58): that
# option exists only from FFmpeg 9.0
# (https://github.com/FFmpeg/FFmpeg/commit/3503b19711cc6c0494ee5272a3fe28cc5bbb2889),
# and the apt ffmpeg a CI runner has is older: 8.0.1 on `ubuntu-latest`, Ubuntu 26.04
# (https://github.com/actions/runner-images/blob/019926a6599fc2a2d86d8a85b0ab85e507b1923f/README.md?plain=1#L23,
# https://launchpad.net/ubuntu/resolute/+source/ffmpeg).
SCALE_EVEN = "scale=trunc(iw/2)*2:trunc(ih/2)*2:flags=neighbor"
# VP9 constant-quality knob (with `-b:v 0`, no target bitrate).
VP9_CRF = "36"
# Without it the muxers stamp every file with ffmpeg's version (MP4's `©too`
# atom, Matroska's MuxingApp/WritingApp) and Matroska gives each track a random
# TrackUID
# (https://github.com/FFmpeg/FFmpeg/blob/n9.0/libavformat/movenc.c#L4854-L4857,
# https://github.com/FFmpeg/FFmpeg/blob/n9.0/libavformat/matroskaenc.c#L2617-L2629,
# https://github.com/FFmpeg/FFmpeg/blob/n9.0/libavformat/matroskaenc.c#L3597-L3600),
# so a regen whose frames did not change still re-commits every clip.
BITEXACT = ("-fflags", "+bitexact")


def encode_mp4_webm(frames_glob, fps, vf, out_stem):
    """Encode a FRAME_PATTERN sequence at `fps`, through the `vf` filter, to
    BOTH `{out_stem}.mp4` and `{out_stem}.webm`."""
    ffmpeg(
        "-framerate",
        str(fps),
        "-i",
        frames_glob,
        "-movflags",
        "+faststart",
        "-pix_fmt",
        "yuv420p",
        *BITEXACT,
        "-vf",
        vf,
        f"{out_stem}.mp4",
    )
    ffmpeg(
        "-framerate",
        str(fps),
        "-i",
        frames_glob,
        "-c:v",
        "libvpx-vp9",
        "-b:v",
        "0",
        "-crf",
        VP9_CRF,
        "-row-mt",
        "1",
        "-pix_fmt",
        "yuv420p",
        *BITEXACT,
        "-vf",
        vf,
        f"{out_stem}.webm",
    )


def poster_frame(frames_dir, job):
    """The frame `job["poster"]` seconds in, else the first: a staged clip whose
    opening seconds are pre-action posters on the money shot."""
    return frames_dir / (
        FRAME_PATTERN % (int(round(job.get("poster", 0) * job["fps"], 6)) + 1)
    )


def run_clip(job, out_dirs, work, intermediates):
    fps = job["fps"]
    cid = job["id"]
    frames = work / f"frames-{cid}"
    snap(
        None,
        cols=job["cols"],
        rows=job["rows"],
        hour=job["hour"],
        look=job_look(job),
        extra=job.get("extra", ()),
        gif={"duration": job["duration"], "fps": fps},
        frames_dir=frames,
    )
    # Optional `crop` ("W:H:X:Y", in the unscaled render's px space) frames
    # a close-up on a fixed region. NB: this singular clip-level `crop` is
    # unrelated to the separate kind:"crop" job (run_crop), which reads a plural
    # `crops` dict off a `from` render — different mechanism, different key.
    crop = job.get("crop")
    vf = f"crop={crop},{SCALE_EVEN}" if crop else SCALE_EVEN
    # RGB, not a copy of the frame: the snapshot writes opaque RGBA, far larger.
    with Image.open(poster_frame(frames, job)) as im:
        poster = im.convert("RGB")
    if crop:
        poster = crop_box(poster, crop, cid)
    for d in out_dirs:
        encode_mp4_webm(str(frames / FRAME_PATTERN), fps, vf, str(d / cid))
        poster.save(d / f"{cid}-poster.png")


def run_wasm_still(job, out_dirs, work, intermediates):
    # A REAL frame of the pixtuoid-web Office per wasm-still job, deterministic
    # per job under the TZ=UTC pin; site-only, so no gate compares it. A job's
    # `advance_ms` reaches far enough into the loop that the cast has walked in.
    subprocess.run(
        [
            "cargo",
            "build",
            "--release",
            "-p",
            "pixtuoid-web",
            "--example",
            "hero_still",
        ],
        check=True,
        cwd=ROOT,
    )
    # A job names what it sets, and hero_still's default owns the framing.
    # `t0_ms` (an exact epoch) and `hour` (a 0-23 convenience) are mutually
    # exclusive time pins; hero_still prefers `--t0-ms` if both are given.
    flags = {
        "w": "--width",
        "h": "--height",
        "t0_ms": "--t0-ms",
        "hour": "--hour",
        "advance_ms": "--advance-ms",
        "weather": "--weather",
        "seed": "--seed",
    }
    args = [
        a for key, flag in flags.items() if key in job for a in (flag, str(job[key]))
    ]
    for d in out_dirs:
        subprocess.run(
            [
                str(ROOT / "target/release/examples/hero_still"),
                str(d / f"{job['id']}.png"),
                *args,
            ],
            check=True,
        )


def run_proof(job, out_dirs, work, intermediates):
    # ONE snapshot --proof pass renders BOTH compositions (wide + tall) from the
    # same session-driven reducer replay; the poster is a designated frame COPY,
    # so it stays pixel-gated while the encodes stay presence-only.
    fps = job["fps"]
    # In --check only the poster frame matters: rendering a deterministic PREFIX
    # of the timeline (through the poster frame) yields the identical poster.
    secs = int(job["poster"]) + 2 if CHECK_MODE else job["duration"]
    frames = work / "proof-frames"
    subprocess.run(
        [
            str(SNAP),
            "--proof",
            str(ROOT / job["session"]),
            "--frames-dir",
            str(frames),
            "--proof-fps",
            str(fps),
            "--proof-secs",
            str(secs),
            "--cols",
            str(job["cols"]),
            "--rows",
            str(job["rows"]),
            "--now-hour",
            str(job["hour"]),
            "--theme",
            job["theme"],
            "--weather",
            "clear",
            *LOOK_ARGS[job_look(job)],
            *(["--now-day", str(job["day"])] if "day" in job else []),
        ],
        check=True,
        stdout=subprocess.DEVNULL,
    )
    for layout, suffix in (("wide", ""), ("tall", "-tall")):
        ldir = frames / layout
        for d in out_dirs:
            shutil.copyfile(
                poster_frame(ldir, job), d / f"{job['id']}{suffix}-poster.png"
            )
            if CHECK_MODE:
                continue
            encode_mp4_webm(
                str(ldir / FRAME_PATTERN),
                fps,
                SCALE_EVEN,
                str(d / f"{job['id']}{suffix}"),
            )


HANDLERS = {
    "render": run_render,
    "crop": run_crop,
    "composite": run_composite,
    "gif": run_gif,
    "clip": run_clip,
    "wasm-still": run_wasm_still,
    "proof": run_proof,
}


def _presence_only_names(manifest, target):
    """Filenames owned by clip/gif jobs for `target` — outputs --check skips
    rendering (their encodes aren't byte-stable cross-version), so they're
    presence-checked, never pixel-gated. Derived from the MANIFEST, not a name-shape rule: a
    `-poster.png` suffix rule silently exempted a deterministic render still that
    merely kept a poster name when its job flipped clip→render."""
    return {
        name
        for job in manifest
        if target in job["targets"]
        for name in _expected_presence_outputs(job)
    }


def _expected_presence_outputs(job):
    """Committed filenames a presence-only (clip/gif) job owns."""
    if job["kind"] == "gif":
        return [f"{job['id']}.gif"]
    if job["kind"] == "clip":
        return [f"{job['id']}.mp4", f"{job['id']}.webm", f"{job['id']}-poster.png"]
    if job["kind"] == "proof":
        return [
            f"{job['id']}{s}.{ext}" for s in ("", "-tall") for ext in ("mp4", "webm")
        ]
    return []


def run_check(out_base, work, manifest, only=None):
    """Pixel-diff every committed STILL against a fresh render; presence-check the
    clip/gif jobs' outputs (clips, gif, clip posters) without regenerating them."""
    failures = []
    DIFF_DIR.mkdir(parents=True, exist_ok=True)
    for target, tdir in out_base.items():
        if only and target != only:
            continue
        committed_dir = TARGET_DIRS[target]
        produced = {p.name for p in tdir.iterdir() if p.is_file()}
        presence_only = _presence_only_names(manifest, target)

        for c in sorted(
            (p for p in committed_dir.iterdir() if p.is_file()), key=lambda p: p.name
        ):
            name = c.name
            if name in NOT_GENERATED:
                continue
            if name in presence_only:
                print(f"  present (not pixel-gated): {target}/{name}")
                continue
            if name not in produced:
                failures.append(f"NOT REGENERATED: {target}/{name}")
                continue
            diff = DIFF_DIR / f"diff-{target}-{name}"
            rc = subprocess.run(
                [sys.executable, str(COMPARE), str(c), str(tdir / name), str(diff)],
                check=False,
            ).returncode
            if rc != 0:
                failures.append(f"PIXEL DRIFT: {target}/{name} (compare rc={rc})")

        for name in sorted(produced):
            if not (committed_dir / name).exists():
                failures.append(f"NEW (uncommitted) output: {target}/{name}")

    # Presence-only outputs are skipped in --check, so the committed-dir walk
    # above can't catch one that's MISSING; assert them from the MANIFEST.
    for job in manifest:
        for t in job["targets"]:
            if only and t != only:
                continue
            for name in _expected_presence_outputs(job):
                if not (TARGET_DIRS[t] / name).exists():
                    failures.append(f"MISSING (per manifest): {t}/{name}")

    print()
    if failures:
        print(f"\033[31mgen-check FAILED — {len(failures)} issue(s):\033[0m")
        for x in failures:
            print(f"  ✗ {x}")
        return 1
    print("\033[32mgen-media --check OK.\033[0m")
    return 0


def main():
    ap = argparse.ArgumentParser(
        description="Regenerate office media from scripts/media.json"
    )
    ap.add_argument(
        "--check",
        action="store_true",
        help="render to a temp dir and diff vs committed; write nothing",
    )
    ap.add_argument("--only", choices=["docs", "site"], help="restrict to one surface")
    ap.add_argument("--jobs", help="comma-separated job ids to run (default: all)")
    args = ap.parse_args()
    global CHECK_MODE
    CHECK_MODE = args.check

    # Pin TZ=UTC for EVERY render (inherited by every subprocess) so the office's
    # epoch-derived weather slot + lighting phase — snapshot reads --now-hour as a
    # `TimeZone::system()` wall time — are machine-independent. Without it a dev box and
    # the UTC CI runner render different frames and gen-check calls that drift.
    os.environ["TZ"] = "UTC"

    only_jobs = set(args.jobs.split(",")) if args.jobs else None

    # Validate --jobs BEFORE the release build: an unknown id would otherwise be
    # a silent no-op that still prints "wrote media → …".
    manifest = json.loads(MANIFEST.read_text(encoding="utf-8"))
    if only_jobs:
        known = {j["id"] for j in manifest}
        unknown = sorted(only_jobs - known)
        if unknown:
            sys.exit(
                f"gen-media: unknown job id(s): {', '.join(unknown)}\n"
                f"available: {', '.join(sorted(known))}"
            )

    build_once()
    work = Path(tempfile.mkdtemp(prefix="gen-media-"))

    if args.check:
        out_base = {t: work / f"out-{t}" for t in TARGET_DIRS}
    else:
        out_base = dict(TARGET_DIRS)
    for d in out_base.values():
        d.mkdir(parents=True, exist_ok=True)

    intermediates = {}
    try:
        for job in manifest:
            if only_jobs and job["id"] not in only_jobs:
                continue
            targets = [t for t in job["targets"] if not args.only or t == args.only]
            if not targets:
                continue
            # Clips/gif are presence-checked from the manifest, so don't waste
            # minutes rendering + vp9-encoding them under --check.
            if args.check and job["kind"] in ("gif", "clip"):
                print(
                    f"· {job['id']} ({job['kind']}) → presence-only, skipped in --check"
                )
                continue
            out_dirs = [out_base[t] for t in targets]
            print(f"· {job['id']} ({job['kind']}) → {', '.join(targets)}")
            HANDLERS[job["kind"]](job, out_dirs, work, intermediates)

        if args.check:
            sys.exit(run_check(out_base, work, manifest, only=args.only))

        surfaces = [args.only] if args.only else list(TARGET_DIRS)
        print(f"\nwrote media → {', '.join(str(TARGET_DIRS[t]) for t in surfaces)}")
    finally:
        shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    main()
