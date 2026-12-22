"""One offline trial workspace per stdio session. No model is started here."""
import argparse
import ctypes
import errno
from pathlib import Path
import shutil
import socket
import subprocess
import sys
import tempfile


def offline_policy(output):
    """Emit a libseccomp filter for bwrap, permitting local socket pairs."""
    lib = ctypes.CDLL("libseccomp.so.2")
    number = ctypes.c_int
    pointer = ctypes.c_void_p

    class Compare(ctypes.Structure):
        _fields_ = [("arg", ctypes.c_uint), ("op", number),
                    ("a", ctypes.c_uint64), ("b", ctypes.c_uint64)]

    lib.seccomp_init.argtypes = [ctypes.c_uint32]
    lib.seccomp_init.restype = pointer
    lib.seccomp_syscall_resolve_name.argtypes = [ctypes.c_char_p]
    lib.seccomp_rule_add_array.argtypes = [pointer, ctypes.c_uint32, number, ctypes.c_uint,
                                           ctypes.POINTER(Compare)]
    lib.seccomp_export_bpf.argtypes = [pointer, number]
    lib.seccomp_release.argtypes = [pointer]
    ctx = lib.seccomp_init(0x7fff0000)  # SCMP_ACT_ALLOW
    if not ctx:
        raise RuntimeError("seccomp initialization failed")
    try:
        # SCMP_CMP_NE on the socket domain. Also deny io_uring network operations.
        domain = Compare(0, 1, socket.AF_UNIX, 0)
        for name in (b"socket", b"io_uring_setup"):
            nr = lib.seccomp_syscall_resolve_name(name)
            arguments = (1, ctypes.byref(domain)) if name == b"socket" else (0, None)
            if nr < 0 or lib.seccomp_rule_add_array(ctx, 0x50000 | errno.EPERM, nr, *arguments):
                raise RuntimeError("seccomp rule failed")
        if lib.seccomp_export_bpf(ctx, output.fileno()):
            raise RuntimeError("seccomp export failed")
        output.seek(0)
    finally:
        lib.seccomp_release(ctx)


def start(args):
    checkout, tools = args.repo.resolve(), args.tools.resolve()
    is_go = (checkout / "src/go/printer").is_dir()
    sdk = "/repo" if is_go else "/sdk"
    mounts = {
        "/usr": Path("/usr"),
        "/etc/passwd": Path("/etc/passwd"),
        "/etc/group": Path("/etc/group"),
        "/bin-tools/rg": Path(shutil.which("rg")).resolve(),
        "/bin-tools/node": Path(shutil.which("node")).resolve(),
        "/bin-tools/gopls": tools / "servers/gopls",
        "/node_modules": tools / "servers/node_modules",
        "/python": Path(sys.base_prefix),
        "/deps": tools / "deps",
        "/worker.py": Path(__file__).resolve().with_name("worker.py"),
    }
    if not is_go:
        mounts["/sdk"] = tools / "sdk/go"
    if args.optional:
        mounts["/bin-tools/st"] = Path(__file__).resolve().with_name("st")
        mounts["/libexec/st"] = args.optional.resolve()
        mounts["/libexec/lsp/pyright-langserver"] = (
            Path(__file__).resolve().parents[1] / "transport/pyright-langserver"
        )
    env = dict(HOME="/tmp/home", PATH=f"/bin-tools:{sdk}/bin:/node_modules/.bin:/python/bin:/usr/bin",
               LANG="C.UTF-8", TZ="UTC", PYTHONDONTWRITEBYTECODE="1",
               GOPROXY="off", GOROOT=sdk, GOTOOLCHAIN="local", GOWORK="off",
               GOCACHE="/tmp/go-cache", GOTELEMETRY="off", GOMAXPROCS="4")
    if (checkout / "django").is_dir():
        env["PYTHONPATH"] = "/repo:/deps"
    with tempfile.TemporaryFile() as policy:
        offline_policy(policy)
        fd = policy.fileno()
        cmd = ["bwrap", "--die-with-parent", "--new-session", "--unshare-user",
               "--disable-userns", "--unshare-pid", "--unshare-ipc", "--unshare-uts",
               "--cap-drop", "ALL", "--clearenv", "--seccomp", str(fd)]
        for target, source in mounts.items():
            cmd.extend(["--ro-bind", str(source), target])
        for name, value in env.items():
            cmd.extend(["--setenv", name, value])
        for alias in ("lib", "lib64", "bin", "sbin"):
            cmd.extend(["--symlink", "usr/" + alias, "/" + alias])
        cmd.extend(["--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp",
                    "--dir", "/tmp/home", "--bind", str(checkout), "/repo",
                    "--ro-bind", str(checkout / ".git"), "/repo/.git", "--chdir", "/repo"])
        if args.optional:
            args.log.touch(exist_ok=False)
            cmd.extend(["--bind", str(args.log.resolve()), "/calls.jsonl"])
        if args.grade:
            cmd.extend(["--ro-bind", str(Path(__file__).resolve().parents[1]), "/grade",
                        "--", "/python/bin/python3", "-B", "/grade/grade.py",
                        args.grade, "/repo", "--deps", "/deps"])
        else:
            cmd.extend(["--", "/usr/bin/python3", "-IS", "/worker.py"])
        return subprocess.call(cmd, pass_fds=(fd,))


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("repo", type=Path)
    p.add_argument("tools", type=Path)
    p.add_argument("--optional", type=Path, help="frozen executable")
    p.add_argument("--log", type=Path, help="new wrapper log outside the checkout")
    p.add_argument("--grade", help="run only after the trial, on a fresh copy")
    args = p.parse_args()
    if args.grade and args.optional:
        p.error("grading is separate from the optional arm")
    if bool(args.optional) != bool(args.log):
        p.error("--optional and --log must be supplied together")
    sys.exit(start(args))
