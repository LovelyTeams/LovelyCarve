"""Forensic export and read-fault rules: exports never overwrite, a digest over
synthesized zeroes is incomplete (exit 2), raw bytes over them fail, in one-shot
commands, batches and the case backend, and results that lack a directory or a
volume say so."""
import hashlib
import json
import shutil
import socket
import struct
import zipfile

from cli_optical_tests import iso_fixture
from cli_support import REPOSITORY, backend_records, request

PATH = "/dfvfs_ext2/part:0/passwords.txt"


def faults_of(digest):
    return {key: digest[key] for key in ("readFaultsDetected", "syntheticBytes", "badRegions")}


def unreadable_directories(cli, root):
    """A directory that cannot be read never passes for an empty one: commands
    say which directories their results lack and end with status 2."""
    image = root / "unreadable" / "disc.iso"
    image.parent.mkdir()
    image.write_bytes(iso_fixture(missing=b"BROKEN")[0])
    case = root / "unreadable-case"
    scope = ("-C", case)
    volume, broken = "/disc/part:0", "/disc/part:0/BROKEN"
    cli.run("case", "new", case, "--name", "Unreadable")
    [index] = cli.json(*scope, "evidence", "add", image, "--wait")["indexes"]
    [missing] = index["unreadableDirs"]
    assert (index["state"], index["unreadableDirCount"], missing["path"]) == ("partial", 1, broken), index
    assert "exceeds volume" in missing["error"], index
    [listed] = cli.json(*scope, "volumes")["items"]
    assert (listed["index"], listed["unreadableDirs"]) == ("partial", [missing]), listed
    assert broken in cli.run(*scope, "index", "ls").stdout
    # The index does not answer for it: opening it reads it again.
    for command in (("ls", broken), ("ls", broken, "--sort", "size"), ("tree", broken), ("export", broken, "-o", root / "broken")):
        assert "exceeds volume" in cli.run(*scope, *command, expected=1).stderr.replace("\n│ ", " "), command
    outputs = root / "unreadable-outputs"
    outputs.mkdir()
    for command in (
        ("tree", volume), ("find", "*"), ("find", "*", "--under", broken), ("grep", "payload", volume),
        ("bodyfile", volume, "-o", outputs / "body.txt"), ("index", "export", volume, "-o", outputs / "index.jsonl"),
        ("timeline", "build"), ("timeline", "ls"), ("timeline", "stats"), ("timeline", "export", "-o", outputs / "timeline.csv"),
    ):
        result = cli.run("--json", *scope, *command, expected=2)
        assert json.loads(result.stdout)["unreadableDirs"] == [missing], (command, result.stdout)
        assert broken in result.stderr, (command, result.stderr)
    for options in ((), ("--zip",)):
        result = cli.run("--json", *scope, "export", volume, *options, "-o", outputs / f"volume{len(options)}", expected=2)
        [exported] = json.loads(result.stdout)["items"]
        assert (exported["fileCount"], exported["failedCount"], exported["failures"]) == (1, 1, [missing]), exported
    # Only what a command covers counts.
    for command in (("grep", "payload", volume + "/PAYLOAD.BIN"), ("timeline", "ls", "--type", "2"), ("timeline", "status")):
        cli.json(*scope, *command)
    # Without the source the index says why it has nothing to show.
    image.rename(root / "moved.iso")
    assert "exceeds volume" in cli.run(*scope, "ls", broken, expected=1).stderr.replace("\n│ ", " ")
    assert len(cli.json(*scope, "ls", volume)["items"]) >= 2


def swap_disk(volume):
    """A disk whose first partition is swap space and whose second is `volume`."""
    swap = bytearray(1 << 20)
    swap[4086:4096] = b"SWAPSPACE2"
    record = bytearray(512)
    start = 2048
    for slot, (kind, size) in enumerate(((0x82, len(swap)), (0x83, len(volume)))):
        struct.pack_into("<xxxxBxxxII", record, 446 + 16 * slot, kind, start, size // 512)
        start += size // 512
    record[510:] = b"\x55\xaa"
    return record + bytes(2047 * 512) + swap + volume


def unindexed_volume(cli, root):
    """A search or a timeline names the volumes it lacks for want of an index,
    and ends with status 2. A partition without a file system is none of them."""
    image, case = root / "disk.raw", root / "unindexed-case"
    image.write_bytes(swap_disk((REPOSITORY / "src-tauri/vendor/ext4-view/test_data/audit_ext.bin").read_bytes()))
    cli.run("case", "new", case, "--name", "Unindexed")
    cli.run("-C", case, "evidence", "add", image, "--as", "ev", "--wait")
    commands = {"grep": ("grep", "password", "/ev"), "build": ("timeline", "build"), "ls": ("timeline", "ls"), "stats": ("timeline", "stats")}
    _, rows = cli.batch([
        request("find", "find", "*"),
        *(request(key, *command) for key, command in commands.items()),
        request("wait", "tasks", "wait"),
        request("rm", "index", "rm", "/ev/part:1", "-y"),
        *(request(f"{key}-without", *command) for key, command in commands.items()),
        request("events", "timeline", "ls", "--type", "2"),
        request("saved", "search", "ls"),
    ], "-C", case, expected=2)
    rows = {row["id"]: row for row in rows}
    assert rows["find"]["result"]["unindexed"] == [] and "warning" not in rows["find"], rows["find"]
    for key in commands:
        assert "unindexed" not in rows[key]["result"] and "warning" not in rows[key], rows[key]
        lacking = rows[f"{key}-without"]
        assert lacking["result"]["unindexed"] == ["/ev/part:1"], lacking
        assert lacking["warning"]["details"]["fields"] == {"unindexed": ["/ev/part:1"]}, lacking
    # Plugin events do not come from the index.
    assert "unindexed" not in rows["events"]["result"], rows["events"]
    assert [item.get("unindexed") for item in rows["saved"]["result"]["items"]] == [["/ev/part:1"], None], rows["saved"]


def test_integrity(cli, root):
    fixture = REPOSITORY / "src-tauri/vendor/vmdk/tests/data/dfvfs_ext2.vmdk"
    evidence = root / "evidence"
    evidence.mkdir()
    (evidence / "hello.txt").write_bytes(b"authentic")
    scope = ("--image", evidence)
    source = "/evidence/folder:"
    # Existing destinations survive file, ZIP and tree exports.
    existing = root / "existing.bin"
    existing.write_bytes(b"do not replace")
    for command in (("export", source + "/hello.txt"), ("export", source, "--zip"), ("export", source)):
        cli.run(*scope, *command, "-o", existing, expected=1)
        assert existing.read_bytes() == b"do not replace"
    tree = root / "existing-tree"
    tree.mkdir()
    cli.run(*scope, "export", source, "-o", tree, expected=1)
    assert list(tree.iterdir()) == []
    archive = root / "new.zip"
    cli.run(*scope, "export", source, "--zip", "-o", archive)
    with zipfile.ZipFile(archive) as exported:
        assert exported.read("hello.txt") == b"authentic"
    new_tree = root / "parent/new-tree"
    cli.run(*scope, "export", source, "-o", new_tree)
    assert (new_tree / "hello.txt").read_bytes() == b"authentic"
    cli.run(*scope, "export", source + "/hello.txt", "--zip", "-o", root / "file.zip", expected=1)
    assert not (root / "file.zip").exists()

    # The truncated copy keeps the name, so it has the same alias and addresses.
    damaged = root / "truncated" / fixture.name
    damaged.parent.mkdir()
    shutil.copyfile(fixture, damaged)
    with damaged.open("r+b") as stream:
        stream.truncate(192 * 1024)
    intact = cli.json("--image", fixture, "hash", PATH, "--algo", "md5")["items"][0]
    assert intact["md5"] == "39cb097008d17660abd0539891a672af", intact
    assert intact["readFaultsDetected"] is False and intact["syntheticBytes"] == 0 and intact["badRegions"] == []
    # A digest over zero-filled bytes is still returned, but exits 2 with a
    # warning on stderr (even with --quiet), never as a plain success.
    damaged_scope = ("--image", damaged)
    partial = cli.run("--json", "-q", *damaged_scope, "hash", PATH, "--algo", "md5", expected=2)
    digest = json.loads(partial.stdout)["items"][0]
    assert digest["md5"] == hashlib.md5(bytes(116)).hexdigest(), digest
    assert digest["readFaultsDetected"] and digest["syntheticBytes"] == 116, digest
    assert sum(region["len"] for region in digest["badRegions"]) == 116
    warning = json.loads(partial.stderr)["warning"]
    assert warning["code"] == "incompleteResult", warning
    assert warning["details"]["fields"] == {"items.readFaultsDetected": True, "items.syntheticBytes": 116}, warning
    filtered = cli.run(*damaged_scope, "hash", PATH, "--algo", "md5", "--jq", ".items[0].md5", expected=2)
    assert filtered.stdout == digest["md5"] + "\n" and json.loads(filtered.stderr)["warning"] == warning, filtered
    no_match = cli.run(*damaged_scope, "hash", PATH, "--algo", "md5", "--jq", "empty", expected=2)
    assert no_match.stdout == "" and json.loads(no_match.stderr)["warning"] == warning, no_match
    failed_filter = cli.run(*damaged_scope, "hash", PATH, "--algo", "md5", "--jq", 'error("bad filter")', expected=1)
    diagnostics = [json.loads(line) for line in failed_filter.stderr.splitlines()]
    assert failed_filter.stdout == "" and diagnostics[0]["warning"] == warning, failed_filter
    assert diagnostics[1]["error"]["code"] == "invalidInput", failed_filter
    framed = cli.run("-q", *damaged_scope, "hash", PATH, "--algo", "md5", expected=2)
    assert "readFaultsDetected" in framed.stderr and "┌" in framed.stderr, framed.stderr
    observed = cli.run("--events", *damaged_scope, "hash", PATH, "--algo", "md5", expected=2)
    events = [json.loads(line) for line in observed.stderr.splitlines() if line.startswith("{")]
    warning = next(event["payload"] for event in events if event["event"] == "cli-warning")
    assert warning["code"] == "incompleteResult" and warning["details"]["fields"]["items.syntheticBytes"] == 116, warning
    # Raw bytes cannot carry the audit: reads over synthesized zeroes fail.
    assert len(cli.run("--image", fixture, "cat", PATH, binary=True).stdout) == 116
    for options in ((), ("--offset", "4", "--length", "8")):
        failure = cli.run(*damaged_scope, "cat", PATH, *options, expected=1)
        assert "readFaultsDetected" in failure.stderr or "合成补零" in failure.stderr, failure.stderr
    failure = cli.run("--json", *damaged_scope, "cat", PATH, expected=1)
    assert failure.stdout == "" and json.loads(failure.stderr)["error"]["code"] == "readFaultsDetected", failure
    saved = root / "failed-read.bin"
    _, rows = cli.batch([
        request("hash", "hash", PATH, "--algo", "md5"),
        request("read", "cat", PATH, output=saved),
        request("range", "cat", PATH, "--offset", "4", "--length", "8"),
        # Earlier faults (and cached bad sectors) must not hide later reports
        # or spoil a zero-length read.
        request("again", "hash", PATH, "--algo", "md5"),
        request("empty", "cat", PATH, "--length", "0"),
    ], *damaged_scope, expected=1)
    rows = {row["id"]: row for row in rows}
    assert rows["hash"]["result"]["items"][0] == rows["again"]["result"]["items"][0] == digest
    for key in ("hash", "again"):
        assert rows[key]["warning"]["code"] == "incompleteResult", rows[key]
        assert rows[key]["warning"]["details"]["fields"]["items.syntheticBytes"] == 116, rows[key]
    assert not saved.exists()
    for key, length in (("read", 116), ("range", 8)):
        row = rows[key]
        assert "error" in row and "result" not in row, row
        assert row["error"]["code"] == "readFaultsDetected", row
        faults = row["error"]["details"]
        assert faults["readFaultsDetected"] and faults["syntheticBytes"] == length, row
        assert sum(region["len"] for region in faults["badRegions"]) == length
    assert rows["empty"]["result"] == {"encoding": "hex", "data": ""}, rows["empty"]

    # The case backend judges results the same way, and a failed stream ends
    # with the fault report without taking the backend down.
    case = root / "case"
    cli.run("case", "new", case, "--name", "Integrity")
    cli.run("-C", case, "evidence", "add", damaged, "--as", "dfvfs_ext2")
    cli.json("-C", case, "case", "open")
    try:
        assert cli.json("-C", case, "hash", PATH, "--algo", "md5", expected=2)["items"][0] == digest
        remote_filter = cli.run("-C", case, "hash", PATH, "--algo", "md5", "--jq", ".items[0].md5", expected=2)
        assert remote_filter.stdout == filtered.stdout and json.loads(remote_filter.stderr)["warning"] == warning
        for options in ((), ("--offset", "4", "--length", "8")):
            cli.run("-C", case, "cat", PATH, *options, expected=1, binary=True)
        record = json.loads(backend_records(root)[0].read_text(encoding="utf-8"))
        command = cli.json("--dry-run", "cat", PATH)["request"]
        work = {"kind": "run", "command": command, "options": {"tz": None, "yes": False}}
        with socket.create_connection(("127.0.0.1", record["port"]), timeout=30) as connection:
            connection.sendall((json.dumps({"token": record["token"], "work": work}) + "\n").encode())
            with connection.makefile("rb") as stream:
                assert json.loads(stream.readline())["kind"] == "stream"
                while True:
                    length = struct.unpack("<I", stream.read(4))[0]
                    if length == 0:
                        break
                    stream.read(length)
                failure = json.loads(stream.readline())
        assert failure["kind"] == "error" and failure["error"]["code"] == "readFaultsDetected", failure
        assert failure["error"]["details"] == faults_of(digest), failure
        assert cli.json("-C", case, "case", "status")["process"]["mode"] == "Backend"
    finally:
        cli.run("-C", case, "case", "close")
    unreadable_directories(cli, root)
    unindexed_volume(cli, root)
    print("CLI integrity tests passed: no-clobber exports, incomplete digests, failed raw reads in one-shot, batch and backend, unreadable directories, volumes without an index")
