"""Score exact call lines and review suggestions separately on a pinned Godot checkout."""

import argparse
import json
import os
import subprocess
import tempfile
import time
from collections import Counter
from pathlib import Path

from probe import rpc

REVISION = "1c0ed854a9a9ecf52891d1bba3b2f1eea2eea886"
SOURCE = "core/math/aabb.cpp"
HEADER = "core/math/aabb.h"
TESTS = "tests/core/math/test_aabb.cpp"
# Reviewed independently of clangd. Count distinct call lines in tracked C++
# files, including tests. Omit declarations, method registrations and strings.
AXES = {
    "get_longest_axis_index": {
        "core/math/delaunay_3d.h": [219],
        "core/math/quick_hull.cpp": [70],
        "core/math/triangle_mesh.cpp": [53],
        "editor/scene/3d/mesh_instance_3d_editor_plugin.cpp": [150, 187],
        "modules/godot_physics_3d/godot_shape_3d.cpp": [1546],
        "modules/lightmapper_rd/lightmapper_rd.cpp": [269],
        "scene/3d/gpu_particles_collision_3d.cpp": [235],
        "scene/3d/lightmap_gi.cpp": [697, 1280],
        "scene/3d/voxel_gi.cpp": [413],
        "scene/3d/voxelizer.cpp": [676],
        TESTS: [359],
    },
    "get_shortest_axis_index": {TESTS: [369]},
    "get_longest_axis": {TESTS: [356]},
    "get_shortest_axis": {TESTS: [366]},
    "find_intersects_ray": {
        SOURCE: [431],
        HEADER: [84],
        TESTS: [238, 242, 248, 255, 259, 263],
    },
}
# Same spelling on Plane (130) and Face3 (985) in the very same source file.
PHYSICS = "modules/godot_physics_3d"
COLLISION = {"intersects_segment": {PHYSICS + "/godot_shape_3d.cpp": [418, 1336]}}


# Concrete receiver types in production only. The template-dependent
# BOUNDS call at core/math/bvh_abb.h:205 is a separate review question.
SHARED = {
    "intersects_segment": {
        SOURCE: [421],
        "core/math/triangle_mesh.cpp": [224],
        **COLLISION["intersects_segment"],
    },
    "intersects_plane": {"core/math/face3.cpp": [143]},
    "get_volume": {PHYSICS + "/godot_shape_3d.h": [69]},
}


# Repeated line numbers in the answer key represent distinct expressions.
# GCC warnings on specially marked Basis declarations verified the counts.
BASIS = {
    "inverse": {
        "scene/3d/lightmap_gi.cpp": [1184, 1452],
        "scene/3d/retarget_modifier_3d.cpp": [109, 109, 146, 146, 157],
        "scene/3d/voxelizer.cpp": [412],
    },
    "orthonormalized": {
        "scene/3d/convert_transform_modifier_3d.cpp": [472],
        "scene/3d/cpu_particles_3d.cpp": [1239],
        "scene/3d/mesh_instance_3d.cpp": [824],
        "scene/3d/retarget_modifier_3d.cpp": [400],
    },
    "transposed": {
        "scene/3d/lightmap_gi.cpp": [1184],
        "scene/3d/physics/vehicle_body_3d.cpp": [622, 628, 643, 863],
        "scene/3d/retarget_modifier_3d.cpp": [402],
        "scene/3d/voxelizer.cpp": [412],
    },
}
PLANE = {
    "intersects_ray": {
        "modules/navigation_3d/editor/navigation_link_3d_gizmo_plugin.cpp": [231],
        "modules/navigation_3d/editor/navigation_obstacle_3d_editor_plugin.cpp": [
            454,
            493,
            671,
        ],
    },
    "intersects_segment": {
        PHYSICS + "/godot_shape_3d.cpp": [130],
        "modules/gridmap/editor/grid_map_editor_plugin.cpp": [469],
        "modules/navigation_3d/3d/nav_mesh_queries_3d.cpp": [1272],
    },
    "intersect_3": {},
}


def locations(rows):
    return Counter(
        (name, path, line)
        for name, files in rows.items()
        for path, lines in files.items()
        for line in lines
    )


def score(expected, keys, data, review):
    expected_counts = locations(expected)
    truth = set(expected_counts)
    errors = {
        name: data.get(key, {}).get("error", "missing result")
        for name, key in keys.items()
        if not isinstance(data.get(key, {}).get("calls"), dict)
    }
    for unknown in data.keys() - set(keys.values()):
        errors[unknown] = "unexpected result"
    counts = locations(
        {name: data[key]["calls"] for name, key in keys.items() if name not in errors}
    )
    actual = set(counts)
    for (name, _, _), occurrences in counts.items():
        if occurrences != 1:
            errors[name] = "duplicate call line"
    for name, key in keys.items():
        for path, lines in data.get(key, {}).get("multiple", {}).items():
            for line, count in lines.items():
                site = (name, path, int(line))
                if site not in actual or type(count) is not int or count < 2:
                    errors[name] = "invalid multiple entry"
                else:
                    counts[site] = count

    def suggestions(kind):
        result = set()
        for name, key in keys.items():
            for hit in review.get(kind, {}).get(key, []):
                path, line = hit.split(" ", 1)[0].rsplit(":", 1)
                result.add((name, path, int(line)))
        return result

    hints = suggestions("possible")
    checks = suggestions("check")
    missing = truth - actual
    extra = actual - truth
    return {
        "expected": len(truth),
        "found": len(truth & actual),
        "extra": sorted(extra),
        "flagged_extra": len(checks & extra),
        "other_checks": sorted(checks - extra),
        "missing": sorted(missing),
        "expected_positions": expected_counts.total(),
        "matched_positions": (expected_counts & counts).total(),
        "extra_positions": (counts - expected_counts).total(),
        "wrong_counts": sorted(
            (*site, expected_counts[site], counts[site])
            for site in truth & actual
            if counts[site] != expected_counts[site]
        ),
        "exact": not errors and counts == expected_counts,
        "errors": errors,
        "suggested_missing": len(hints & missing),
        "other_suggestions": sorted(hints - missing),
        "unflagged": sorted(missing - hints),
        "check": review.get("check", {}),
        "search_within": review.get("search_within", []),
        "partial": review.get("partial", False),
        "truncated": review.get("truncated", False),
        "files_scanned": review.get("files_scanned", 0),
    }


def score_rename(root, name, replacement, data, review):
    # This task includes the native method registration and excludes the
    # diagnostic string on test_aabb.cpp:360 and non-C++ documentation.
    sites = {
        **AXES[name],
        SOURCE: [291],
        HEADER: [97],
        "core/variant/variant_call.cpp": [2537],
    }
    uris = {(root / path).as_uri(): path for path in sites}
    expected = Counter()
    for path, numbers in sites.items():
        lines = (root / path).read_text(encoding="utf-8").splitlines()
        for number in numbers:
            line = lines[number - 1]
            col = len(line[: line.index(name)].encode("utf-16-le")) // 2
            expected[path, number, col, number, col + len(name), replacement] += 1
    actual = Counter()
    for change in data["documentChanges"]:
        uri = change["textDocument"]["uri"]
        for edit in change["edits"]:
            a, b = edit["range"]["start"], edit["range"]["end"]
            actual[
                uris.get(uri, uri),
                a["line"] + 1,
                a["character"],
                b["line"] + 1,
                b["character"],
                edit["newText"],
            ] += 1
    missing = {(site[0], site[1]) for site in expected - actual}
    hints = {
        (path, line)
        for path, lines in review.get("remaining", {}).items()
        for line in lines
    }
    return {
        "expected": expected.total(),
        "found": (expected & actual).total(),
        "exact": actual == expected,
        "extra": sorted((actual - expected).elements()),
        "missing": sorted((expected - actual).elements()),
        "suggested_missing": len(hints & missing),
        "other_suggestions": sorted(hints - missing),
        "unflagged": sorted(missing - hints),
        "partial": review.get("partial", False),
        "truncated": review.get("truncated", False),
    }


def run(proc, root, passes, warmup):
    rpc(
        proc,
        "initialize",
        {
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": {"name": "godot-probe", "version": "1"},
        },
    )
    rpc(proc, "notifications/initialized", {})
    if warmup:
        # Start clangd and allow time for disk index loading. The requested
        # delay does not guarantee that background indexing has finished.
        reply = rpc(
            proc,
            "tools/call",
            {
                "name": "symbols",
                "arguments": {"path": SOURCE, "server": "clangd", "root": str(root)},
            },
        )
        if reply.get("isError"):
            raise RuntimeError(reply["content"][0]["text"])
        time.sleep(warmup)
    for i in range(passes):
        for label, prefix, expected in [
            ("qualified", "AABB::", AXES),
            ("short", "", AXES),
            ("header", "AABB/", AXES),
            ("collision", "AABB::", COLLISION),
            ("rename", "AABB::", {}),
            ("shared", "AABB::", SHARED),
            ("plane", "", PLANE),
            ("basis", "", BASIS),
        ]:
            keys = {name: prefix + name for name in expected}
            args = {
                "path": HEADER if label == "header" else SOURCE,
                "names": list(keys.values()),
                "server": "clangd",
                "root": str(root),
            }
            if label == "collision":
                args["within"] = PHYSICS
            if label == "shared":
                args["exclude_tests"] = True
            if label == "plane":
                args.update(path="core/math/plane.cpp", within="modules")
            if label == "basis":
                args.update(path="core/math/basis.cpp", within="scene/3d")
            tool = "incoming_calls"
            if label == "rename":
                tool = "rename_preview"
                name = "get_longest_axis_index"
                replacement = "longest_cardinal_axis"
                del args["names"]
                args.update(name=prefix + name, new_name=replacement)
            start = time.monotonic()
            reply = rpc(proc, "tools/call", {"name": tool, "arguments": args})
            blocks = [b["text"] for b in reply["content"]]
            result = {
                "case": label,
                "attempt": i + 1,
                "ms": round(1000 * (time.monotonic() - start)),
                "response_bytes": sum(len(b.encode()) for b in blocks),
            }
            if reply.get("isError"):
                result.update(exact=False, error=blocks[0])
            else:
                data = json.loads(blocks[0])
                review = json.loads(blocks[1])["review"] if len(blocks) > 1 else {}
                if label == "rename":
                    result.update(score_rename(root, name, replacement, data, review))
                else:
                    result.update(score(expected, keys, data, review))
            print(json.dumps(result), flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    parser.add_argument(
        "--binary", default=os.environ.get("STRUCTURED_TOOLS", "structured-tools")
    )
    parser.add_argument("--passes", type=int, default=1)
    parser.add_argument(
        "--warmup",
        type=int,
        default=0,
        help="Seconds after opening the file before scoring",
    )
    parser.add_argument(
        "--no-background",
        action="store_true",
        help="Disable clangd background indexing for a controlled incomplete index",
    )
    args = parser.parse_args()
    root = args.root.resolve(strict=True)
    if (
        args.warmup < 0
        or args.passes < 1
        or not (root / "compile_commands.json").is_file()
    ):
        parser.error(
            "Provide a compilation database, positive passes and nonnegative warmup"
        )
    if subprocess.check_output(
        ["git", "rev-parse", "HEAD"], cwd=root, text=True
    ).strip() != REVISION or subprocess.call(
        ["git", "diff", "--quiet", "HEAD", "--", "*.cpp", "*.h"], cwd=root
    ):
        parser.error(f"Use a clean Godot checkout at {REVISION}")
    with tempfile.TemporaryDirectory() as tmp:
        cfg = Path(tmp) / "config.json"
        command = ["clangd", "-j=4"]
        if args.no_background:
            command.append("--background-index=false")
        cfg.write_text(json.dumps({"servers": {"clangd": {"command": command}}}))
        env = dict(
            os.environ,
            # Isolate the project broker from other sessions and their
            # server settings. The checkout still retains clangd's disk index.
            TMPDIR=tmp,
            TEMP=tmp,
            TMP=tmp,
            STRUCTURED_TOOLS_CONFIG=str(cfg),
            STRUCTURED_TOOLS_KEEP_WARM_SECS="0",
        )
        with subprocess.Popen(
            [args.binary], env=env, text=True, encoding="utf-8", stdin=-1, stdout=-1
        ) as proc:
            run(proc, root, args.passes, args.warmup)


if __name__ == "__main__":
    main()
