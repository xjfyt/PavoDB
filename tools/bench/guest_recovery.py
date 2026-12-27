"""Linux-only disposable VM test. Never formats or mounts a host device.

Supply a matching x86_64 Linux kernel with ext4 built in, virtio-blk, a
static BusyBox, and trusted local PavoDB executables. No root, networking,
accelerator, host filesystem passthrough or existing disk images required.
"""
import argparse
import gzip
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import selectors
import stat
import subprocess
import tempfile
import time

from result_json import read_object


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


# All paths, including the intentionally full volume, are inside the guest.
INIT = r"""#!/bin/busybox sh
export PATH=/bin
/bin/busybox --install -s /bin
mount -t devtmpfs dev /dev
exec </dev/console >/dev/console 2>&1
mount -t proc proc /proc
mount -t sysfs sys /sys
fail() { echo "PAVO_FAIL $1"; poweroff -f; exit 1; }
mode=$(sed -n 's/.*case=\([a-z]*\).*/\1/p' /proc/cmdline)
if [ -f /virtio_blk.ko ]; then insmod /virtio_blk.ko || fail virtio_blk; fi
for n in 1 2 3 4 5; do [ -b /dev/vda ] && break; sleep 1; done
mount -t ext4 /dev/vda /data || fail mount
db=/data/test.pavo
if [ "$mode" != read ]; then
    echo 'CREATE NODE TABLE V(id INT64 PRIMARY KEY, rev INT64, body STRING);
CREATE REL TABLE E(FROM V TO V, mark INT64);
CREATE (a:V {id:0,rev:0}), (b:V {id:1,rev:0}), (a)-[:E {mark:0}]->(a),(a)-[:E {mark:1}]->(b);' |
        pavo --create "$db" --atomic --script || fail setup
    sync
fi
if [ "$mode" = space ]; then
    printf '{"text":"' >/params
    dd if=/dev/zero bs=65536 count=4 2>/dev/null | tr '\000' x >>/params
    echo '"}' >>/params
    dd if=/dev/zero of=/data/fill bs=65536 count=2048 2>/tmp/full && fail capacity
    grep -qi 'No space left' /tmp/full || fail volume
    sync
    pavo --existing "$db" --params-file /params --atomic --script >/tmp/wrote 2>&1 <<'SQL' && fail unexpected_success
MATCH (v:V {id:0}) SET v.rev=1;
UNWIND range(2,49) AS i CREATE (:V {id:i,body:$text});
SQL
    cat /tmp/wrote
    grep -Eiq 'no space left|os error 28' /tmp/wrote || fail expected_ENOSPC
    rm /data/fill
    sync
    echo PAVO_FULL
elif [ "$mode" != read ]; then
    mkfifo /in /out
    pavo-runner </in >/out &
    exec 3>/in 4</out
    ack() {
        read -r answer <&4 || fail no_reply
        echo "$answer" | grep -Fq '"ok":true' || { echo "$answer"; fail transaction; }
    }
    call() { echo "$1" >&3; ack; }
    call '{"id":1,"op":"open","path":"/data/test.pavo"}'
    call '{"id":2,"op":"begin"}'
    call '{"id":3,"op":"execute","query":"MATCH (n:V {id:1}) DETACH DELETE n"}'
    call '{"id":4,"op":"execute","query":"MATCH (n:V {id:0}) SET n.rev=1"}'
    call '{"id":5,"op":"execute","query":"MATCH (a:V {id:0}) CREATE (b:V {id:2,rev:1}), (a)-[:E {mark:2}]->(b), (a)-[:E {mark:3}]->(b)"}'
    if [ "$mode" != before ]; then
        echo '{"id":6,"op":"commit"}' >&3
        if [ "$mode" = ack ]; then ack; fi
    fi
    echo PAVO_CUT
    sleep 60
    fail missed_cut
fi
echo PAVO_RECOVERY
pavo --existing "$db" --format json -c 'MATCH (v:V) RETURN v.id AS id,v.rev AS rev ORDER BY id' || fail reopen
pavo --read-only "$db" --format json -c 'MATCH (a:V)-[e:E]->(b:V) RETURN a.id AS src,e.mark AS mark,b.id AS dst ORDER BY mark' || fail edges
pavo --indexes verify "$db" || fail indexes
pavo --existing "$db" -c 'CREATE (:V {id:100,rev:9})' || fail writer
pavo --disk-query "$db" --format json -c 'MATCH (v:V {id:100}) RETURN v.rev AS ok' || fail post_write
pavo --indexes verify "$db" || fail recheck
echo PAVO_CHECKED
poweroff -f
"""


def archive(out, files):
    def emit(path, mode, data=b"", device=(0, 0)):
        nonlocal ino
        ino += 1
        raw = path.encode("ascii") + b"\x00"
        fields = [ino, mode, 0, 0, 1, 0, len(data), 0, 0, *device, len(raw), 0]
        header = b"070701" + b"".join(f"{x:08x}".encode() for x in fields)
        for chunk in [header + raw, data]:
            out.write(chunk)
            out.write(b"\0" * (-len(chunk) % 4))
    ino = 0
    dirs = {"dev", "proc", "sys", "data", "tmp"}
    for path in files:
        dirs.update(str(p) for p in Path(path).parents if str(p) != ".")
    for directory in sorted(dirs):
        emit(directory, stat.S_IFDIR | 0o755)
    emit("dev/console", stat.S_IFCHR | 0o600, device=(5, 1))
    emit("init", stat.S_IFREG | 0o755, INIT.encode())
    hashes = {"init": hashlib.sha256(INIT.encode()).hexdigest()}
    for path, source in files.items():
        data = source.read_bytes()
        hashes[path] = hashlib.sha256(data).hexdigest()
        emit(path, stat.S_IFREG | 0o755, data)
    emit("TRAILER!!!", 0)
    return hashes


def guest_files(args):
    files = {"bin/busybox": args.busybox, "bin/pavo": args.cli, "bin/pavo-runner": args.runner}
    if args.virtio_blk:
        if not args.virtio_blk.is_file():
            raise ValueError("expected an uncompressed guest virtio_blk module")
        files["virtio_blk.ko"] = args.virtio_blk
    if args.guest_lib64:
        # A trusted, staged x86-64 runtime. Do not mix in libraries from the host.
        for lib in sorted(args.guest_lib64.iterdir()):
            if (lib.is_symlink() or not lib.is_file() or not re.fullmatch(
                    r"(?:ld-linux-x86-64|lib[A-Za-z0-9_+.-]+)\.so(?:\.[0-9]+)*", lib.name)):
                raise ValueError("expected regular shared libraries in --guest-lib64")
            files["lib64/" + lib.name] = lib
        if not {"lib64/ld-linux-x86-64.so.2", "lib64/libc.so.6"} <= files.keys():
            raise ValueError("missing guest loader or libc")
        return files
    for binary in [args.cli, args.runner]:
        deps = subprocess.check_output(["ldd", binary], text=True, timeout=15)
        if "not found" in deps:
            raise RuntimeError("unresolved runtime library")
        for dep in re.findall(r"(/[^\s]+)\s+\(0x[0-9a-f]+\)", deps):
            files[dep.lstrip("/")] = Path(dep)
    return files


def rootfs(args, target):
    files = guest_files(args)
    with gzip.open(target, "wb", compresslevel=1) as out:
        return archive(out, files)


def boot(args, directory, mode):
    marker = b"PAVO_CUT" if mode in ("before", "pending", "ack") else b"PAVO_CHECKED"
    cmd = [args.qemu, "-nodefaults", "-nic", "none", "-display", "none", "-serial", "stdio",
           "-machine", "pc", "-accel", "tcg", "-cpu", "max", "-smp", "1", "-m", "640",
           "-no-reboot", "-kernel", args.kernel, "-initrd", "root.gz",
           "-append", f"console=ttyS0 loglevel=3 panic=1 nokaslr case={mode}",
           "-drive", "file=volume.raw,if=none,id=only,format=raw,cache=none",
           "-device", "virtio-blk-pci,drive=only"]
    if args.qemu_data:
        cmd.extend(["-L", args.qemu_data])
    if args.bios:
        cmd.extend(["-bios", args.bios])
    start = time.monotonic()
    log = b""
    with subprocess.Popen(cmd, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                          stderr=subprocess.STDOUT, cwd=directory) as vm, selectors.DefaultSelector() as sel:
        sel.register(vm.stdout, selectors.EVENT_READ)
        try:
            while time.monotonic() - start < 180:
                if not sel.select(timeout=1):
                    continue
                block = os.read(vm.stdout.fileno(), 16384)
                if not block:
                    break
                log = (log + block)[-32768:]
                if marker in log or b"PAVO_FAIL" in log:
                    break
        finally:
            # Only this process's isolated guest is abruptly stopped.
            if vm.poll() is None:
                vm.kill()
            vm.wait(timeout=15)
    if marker not in log or b"PAVO_FAIL" in log:
        raise RuntimeError(f"{mode}: " + log[-1900:].decode(errors="replace"))
    return log.decode(errors="replace"), round(time.monotonic() - start, 3)


def same_json(actual, expected):
    # Equality in Python also accepts True == 1 and 1.0 == 1.
    return json.dumps(actual, sort_keys=True) == json.dumps(expected, sort_keys=True)


def validate(text, mode):
    start, marker, output = text.partition("PAVO_RECOVERY")
    if not marker or "PAVO_CHECKED" not in output or "PAVO_FAIL" in text:
        raise ValueError("incomplete recovery transcript")
    results = [read_object(line) for line in output.splitlines()
               if line.lstrip().startswith(("{", "["))]
    verify = {"ok": True, "operation": "verify"}
    checks = [verify, {"columns": [], "rows": []}, {"columns": ["ok"], "rows": [[9]]}, verify]
    if (len(results) != 6 or results[0].get("columns") != ["id", "rev"]
            or results[1].get("columns") != ["src", "mark", "dst"]
            or not same_json(results[2:], checks)):
        raise ValueError("index verification or post-recovery write failed")
    rows = [r.get("rows") for r in results[:2]]
    if mode == "space" and "PAVO_FULL" not in start:
        raise ValueError("no ENOSPC evidence")
    old = [[[0, 0], [1, 0]], [[0, 0, 0], [0, 1, 1]]]
    new = [[[0, 1], [2, 1]], [[0, 0, 0], [0, 2, 2], [0, 3, 2]]]
    state = "old" if same_json(rows, old) else "new" if same_json(rows, new) else "partial"
    if state not in {"before": {"old"}, "pending": {"old", "new"},
                     "ack": {"new"}, "space": {"old"}}[mode]:
        raise ValueError(f"unexpected recovered state: {state}")
    return state


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for key in ("qemu", "cli", "runner", "kernel", "busybox"):
        parser.add_argument("--" + key, type=Path, required=True)
    parser.add_argument("--virtio-blk", type=Path, help="matching uncompressed virtio_blk.ko for the guest")
    parser.add_argument("--guest-lib64", type=Path, help="staged guest /lib64, replaces host ldd resolution")
    parser.add_argument("--bios", type=Path)
    parser.add_argument("--qemu-data", type=Path)
    parser.add_argument("--report", type=Path, required=True)
    args = parser.parse_args()
    if platform.system() != "Linux" or platform.machine() != "x86_64" or os.geteuid() == 0:
        parser.error("run as a non-root user on Linux x86_64")
    for key in ("qemu", "cli", "runner", "kernel", "busybox", "bios", "qemu_data",
                "virtio_blk", "guest_lib64"):
        value = getattr(args, key)
        if value:
            setattr(args, key, value.resolve(strict=True))
    if args.report.exists():
        parser.error("provide a new report path")
    report = dict(schema=1, kernel=digest(args.kernel),
                  qemu=subprocess.check_output([args.qemu, "--version"], text=True).splitlines()[0],
                  device="96 MiB ext4, virtio-blk, cache=none", cases={})
    with tempfile.TemporaryDirectory(prefix="pavo-guest-") as tmp:
        root = Path(tmp)
        files = rootfs(args, root / "root.gz")
        report.update(guestFilesSha256=files, cli=files["bin/pavo"], runner=files["bin/pavo-runner"])
        for name in ("before", "pending", "ack", "space"):
            case = report["cases"][name] = {"status": "fail"}
            with tempfile.TemporaryDirectory(dir=root) as trial:
                folder = Path(trial)
                os.link(root / "root.gz", folder / "root.gz")
                try:
                    with (folder / "volume.raw").open("xb") as volume:
                        volume.truncate(96 * 1024 * 1024)
                    subprocess.run(["mkfs.ext4", "-q", "-E", "lazy_itable_init=0,lazy_journal_init=0",
                                    "volume.raw"], cwd=folder, check=True, timeout=60)
                    log, case["bootSeconds"] = boot(args, folder, name)
                    if name != "space":
                        log, case["rebootSeconds"] = boot(args, folder, "read")
                    case.update(state=validate(log, name), status="pass")
                except (RuntimeError, ValueError, subprocess.SubprocessError) as exc:
                    case["error"] = str(exc)[-1900:]
                print(name, case, flush=True)
    with args.report.open("x", encoding="utf-8") as f:
        json.dump(report, f, indent=2)
    return int(any(case["status"] != "pass" for case in report["cases"].values()))


if __name__ == "__main__":
    raise SystemExit(main())
