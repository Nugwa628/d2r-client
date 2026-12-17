param(
    [Parameter(Mandatory)]
    [ValidateSet('Client', 'Dependencies', 'Verify')]
    [string] $Phase
)
$ErrorActionPreference = 'Stop'

# The first two calls supply checkout refs. Verify re-reads them from the
# checked out trees before compilation and before staging. No credentials here.
@'
import os
from pathlib import Path
import re
import sys
import tomllib

root = Path.cwd()
client = root / "d2r-client"

def full(name, rev):
    if not re.fullmatch("[0-9a-fA-F]{40}", rev or ""):
        raise SystemExit(f"{name} must be a full 40-digit commit SHA")
    return rev.lower()

def version_of(tag):
    # SemVer with an optional lowercase v. Numeric prerelease identifiers
    # follow the same leading-zero rule as major, minor and patch.
    number = r"(?:0|[1-9][0-9]*)"
    pre = rf"(?:{number}|[0-9]*[A-Za-z-][0-9A-Za-z-]*)"
    version = tag.removeprefix("v")
    if not re.fullmatch(rf"{number}\.{number}\.{number}(?:-{pre}(?:\.{pre})*)?"
                        r"(?:\+[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?", version):
        raise SystemExit("Expected a version tag such as v1.2.3, 1.2.3 or v1.2.3-rc.1")
    return version

def server_release():
    keys = ("SERVER_REV", "SERVER_TAG", "SERVER_SHA256")
    values = [os.environ.get(key, "") for key in keys]
    overrides = [os.environ.get("OVERRIDE_" + key, "") for key in keys]
    if any(overrides):
        if os.environ["GITHUB_EVENT_NAME"] != "workflow_dispatch" or not all(overrides):
            raise SystemExit("Dispatch overrides require server_rev, server_tag and server_sha256 together")
        values = overrides
    rev, tag, digest = values
    if not (re.fullmatch("[0-9a-fA-F]{40}", rev)
            and re.fullmatch(r"v[A-Za-z0-9][A-Za-z0-9.+-]*", tag)
            and re.fullmatch("[0-9a-fA-F]{64}", digest)):
        raise SystemExit("Set D2_SERVER_REV (full commit), D2_SERVER_RELEASE_TAG (v...) and "
                         "D2_SERVER_RELEASE_SHA256 (ZIP digest) together for one reviewed release")
    return {"SERVER_REV": rev.lower(), "SERVER_TAG": tag, "SERVER_SHA256": digest.lower()}

def output(**pins):
    values = {key: full(key, value) for key, value in pins.items()}
    if sys.argv[1] == "Client":
        if os.environ["GITHUB_EVENT_NAME"] == "push":
            values["version"] = version_of(os.environ["GITHUB_REF_NAME"])
        server = server_release()
        values.update(server=server["SERVER_REV"], server_tag=server["SERVER_TAG"],
                      server_sha256=server["SERVER_SHA256"])
        with open(os.environ["GITHUB_ENV"], "a", encoding="utf-8") as file:
            for key, value in server.items():
                print(f"{key}={value}", file=file)
    with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as file:
        for key, value in values.items():
            print(f"{key}={value}", file=file)
    raise SystemExit(0)

def verify(repo, rev):
    if layout.head(repo) != rev or layout.git(repo, "status", "--porcelain"):
        raise SystemExit(f"Expected clean checkout of {repo.name} at {rev}")

def dep_specs(doc):
    for table in ("dependencies", "dev-dependencies", "build-dependencies"):
        for key, spec in (doc.get(table) or {}).items():
            yield table, key, spec
    for target, tdoc in (doc.get("target") or {}).items():
        if not isinstance(tdoc, dict):
            continue
        for table in ("dependencies", "dev-dependencies", "build-dependencies"):
            for key, spec in (tdoc.get(table) or {}).items():
                yield f"target.{target}.{table}", key, spec
    ws = doc.get("workspace") or {}
    if isinstance(ws, dict):
        for key, spec in (ws.get("dependencies") or {}).items():
            yield "workspace.dependencies", key, spec
    for source, pdoc in (doc.get("patch") or {}).items():
        if not isinstance(pdoc, dict):
            continue
        for key, spec in pdoc.items():
            yield f"patch.{source}", key, spec

def client_manifests(repo):
    manifests = [repo / "Cargo.toml"]
    for folder in ("crates", "tools", "mods"):
        base = repo / folder
        if not base.is_dir():
            continue
        for path in sorted(base.rglob("Cargo.toml")):
            if "target" not in path.relative_to(repo).parts:
                manifests.append(path)
    return manifests

def verify_client_manifests(repo, proto_rev):
    proto_url = f"{layout.GITHUB_HTTPS}d2-proto"
    bnet_name = "bnet-crypt-vm"
    bnet_url = f"{layout.GITHUB_HTTPS}{bnet_name}"
    bnet_source = None
    for path in client_manifests(repo):
        rel = path.relative_to(repo).as_posix()
        doc = tomllib.loads(path.read_text(encoding="utf-8"))
        for table, key, spec in dep_specs(doc):
            if table.startswith("patch.") and re.search(r"[:/]d2-proto(?:\.git)?/?$", table):
                raise SystemExit(f"Unexpected d2-proto patch in {rel} [{table}]")
            if table.startswith("patch.") and re.search(r"[:/]bnet-crypt-vm(?:\.git)?/?$", table):
                raise SystemExit(f"Unexpected {bnet_name} patch in {rel} [{table}]")
            git_url = spec.get("git") if isinstance(spec, dict) else None
            if isinstance(git_url, str) and (
                ((m := layout.GIT_URL_RE.match(git_url)) and m[1] == "d2-proto")
                or re.search(r"[:/]d2-proto(?:\.git)?/?$", git_url)
            ):
                if (
                    git_url != proto_url
                    or spec.get("rev") != proto_rev
                    or any(field in spec for field in ("branch", "tag", "path"))
                ):
                    raise SystemExit(
                        f"Manifest {rel} [{table}] {key} d2-proto pin does not match root {proto_rev}"
                    )
            is_bnet = (
                key == bnet_name
                or (isinstance(spec, dict) and spec.get("package") == bnet_name)
                or (isinstance(git_url, str) and re.search(r"[:/]bnet-crypt-vm(?:\.git)?/?$", git_url))
            )
            if not is_bnet:
                continue
            if rel != "Cargo.toml" or table != "dependencies" or key != bnet_name:
                raise SystemExit(f"Unexpected {bnet_name} declaration in {rel} [{table}] {key}")
            if (
                not isinstance(spec, dict)
                or spec.get("package", bnet_name) != bnet_name
                or git_url != bnet_url
                or not isinstance(spec.get("rev"), str)
                or not re.fullmatch(r"[0-9a-f]{40}", spec["rev"])
                or spec["rev"] == "0" * 40
                or any(field in spec for field in ("branch", "tag", "path"))
            ):
                raise SystemExit(
                    f"Root Cargo.toml [dependencies] {bnet_name} must pin {bnet_url} at a full commit SHA"
                )
            bnet_source = f"git+{bnet_url}?rev={spec['rev']}#{spec['rev']}"
    return bnet_source

client_sha = full("client", os.environ["GITHUB_SHA"])
sys.path[:0] = [str(client / "tools"), str(client / "scripts")]
import d2layout as layout

verify(client, client_sha)
pins = layout.repo_pins(client)
translator = layout.translator_pin(client)
pin = client / "tools/ci/gateway.rev"
if not pin.is_file():
    raise SystemExit("Missing tools/ci/gateway.rev")
raw = pin.read_bytes()
if not re.fullmatch(rb"[0-9a-f]{40}\n", raw) or raw == b"0" * 40 + b"\n":
    raise SystemExit("Expected one full gateway commit in tools/ci/gateway.rev")
gateway = raw[:-1].decode("ascii")
if sys.argv[1] == "Client":
    output(engine=pins["d2r-engine"], proto=pins["d2-proto"], translator=translator, gateway=gateway)

engine = root / "d2r-engine"
verify(engine, pins["d2r-engine"])
casc = layout.repo_pins(engine)["casc-reader-rs"]
if sys.argv[1] == "Dependencies":
    output(casc=casc)

proto_rev = full("d2-proto", pins["d2-proto"])
verify(root / "d2-proto", proto_rev)
verify(root / "casc-reader-rs", casc)
verify(root / layout.TRANSLATOR_REPO, full("translator", translator))
bnet_source = verify_client_manifests(client, proto_rev)

sources = layout.sources(root=root)
if sources["problems"]:
    raise SystemExit("\n".join(sources["problems"]))

# Each workspace may fetch only its own pinned public git sources, without credentials.
forks = {name: rev for name, rev in sources["forks"].items() if name in layout.FORKS}
repo = root / "d2-gateway"
verify(repo, gateway)
allowed = {
    client: forks,
    root / layout.TRANSLATOR_REPO: forks,
    repo: {"d2-proto": full("gateway protocol", layout.repo_pins(repo)["d2-proto"])},
}
for ws, dependencies in allowed.items():
    lock = tomllib.loads((ws / "Cargo.lock").read_text(encoding="utf-8"))
    bnet_matches = 0
    for package in lock["package"]:
        source = package.get("source", "")
        if ws == client and bnet_source and package["name"] == "bnet-crypt-vm":
            if source != bnet_source:
                raise SystemExit(f"Mismatched bnet-crypt-vm lock source in {ws.name}")
            bnet_matches += 1
            continue
        if source.startswith("git+") and not any(
            source == f"git+{layout.GITHUB_HTTPS}{name}?rev={rev}#{rev}"
            for name, rev in dependencies.items()
        ):
            raise SystemExit(f"Unexpected git dependency for {package['name']} in {ws.name}")
    if ws == client and bnet_source:
        if bnet_matches != 1:
            raise SystemExit(f"Expected one bnet-crypt-vm lock entry in {ws.name}, found {bnet_matches}")
        root_pkgs = [p for p in lock["package"] if p["name"] == "d2r-client" and "source" not in p]
        dependents = [
            p for p in lock["package"]
            if any(dep == "bnet-crypt-vm" or dep.startswith("bnet-crypt-vm ") for dep in p.get("dependencies", ()))
        ]
        if len(root_pkgs) != 1 or dependents != root_pkgs:
            raise SystemExit("Expected bnet-crypt-vm to be a direct dependency of d2r-client only")
for name, rev in layout.flat(sources).items():
    print(name, rev)
'@ | python -I -B -X utf8 - $Phase
if ($LASTEXITCODE -ne 0) { throw "Windows source validation failed ($Phase)" }
