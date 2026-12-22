"""Generate disposable benchmark build inputs without writing to the source repo."""
import argparse
import hashlib
from pathlib import Path
import subprocess as sp
import tempfile

PIN = "e6185f231233c64b1dd15a2b37309f8421637404"


def build(repo, target):
    def git(*args):
        return sp.check_output(["git", *args], cwd=repo)

    if git("rev-parse", "HEAD").decode().strip() != PIN:
        raise ValueError(f"expected source {PIN}")
    link = Path(__file__).with_name("link.rs").read_bytes()
    with tempfile.TemporaryDirectory() as work:
        root = Path(work)
        for file in git("ls-tree", "-r", "--name-only", PIN, "--",
                        "Cargo.toml", "Cargo.lock", "src", "tests").decode().splitlines():
            raw = git("show", f"{PIN}:{file}")
            if file == "src/daemon.rs":
                start = raw.index(b"#[cfg(unix)]\nmod link {")
                end = raw.index(b"// Elsewhere, a local port", start)
                raw = raw[:start] + link + b"\n" + raw[end:]
            path = root / file
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(raw)
        sp.run(["cargo", "build", "--release", "--locked", "--offline",
                "--target-dir", target, "-j", "4"], cwd=root, check=True)
    print("Source", PIN)
    print("Transport SHA-256", hashlib.sha256(link).hexdigest())
    print("Binary SHA-256", hashlib.sha256((target / "release/st").read_bytes()).hexdigest())


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("repo", type=Path)
    p.add_argument("target", type=Path)
    args = p.parse_args()
    build(args.repo.resolve(), args.target.resolve())
