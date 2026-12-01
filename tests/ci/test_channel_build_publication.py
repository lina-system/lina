"""Channel handoff binds the request bytes the publication step stores."""
from __future__ import annotations

import copy
import hashlib
import json
import xml.etree.ElementTree as ET
import zipfile

import hermes_yaml
import pytest

from hermes_cli.release_channels import canonical_json
from scripts.releases import channel_publish, handoff
from scripts.releases.channels import preview_identity
from tests.ci.test_desktop_release_tag_admission import _seed_repo, _git
from tests.scripts.test_release_r2 import r2_server


def request_for(base):
    return {"schema": 1, "buildId": "a" * 32, "channel": "unknown-at-build-time", "sequence": 7,
            "repository": "fixture/repo", "commit": "b" * 40, "sourceVersion": "1.2.3",
            "version": "0.0.7", "windowsVersion": "0.0.7.0", "identity": preview_identity("unknown-at-build-time", "c" * 16),
            "bundleEnv": {"HERMES_DATA_DIR_SUFFIX": "different from the prior request"}, "publicBase": base}


@pytest.fixture
def staged_channel(tmp_path, r2_server, request, monkeypatch):
    from scripts.releases.r2_scope import R2Scope
    base = f"http://127.0.0.1:{r2_server.server_port}/hermes-releases"
    if getattr(request, "param", ""):
        monkeypatch.setenv("R2_DISPOSABLE_RUN", "98765" if request.param == "receiver" else request.param)
        monkeypatch.setenv("GITHUB_REPOSITORY_ID", "12345")
        monkeypatch.setenv("CLOUDFLARE_R2_PUBLIC_URL", base)
    scope = R2Scope.configured()
    receiver = getattr(request, "param", "") == "receiver"
    request = request_for(scope.public_base(base))
    if receiver:
        from scripts.releases.channel_releases import product_identity
        request.update(channel="stable", receiverCandidate=True, releaseTag="v0.0.7",
                       identity=product_identity("v0.0.7"), bundleEnv={})
    _origin, clone = _seed_repo(tmp_path)
    request.update(commit=_git("rev-parse", "HEAD", cwd=clone), sourceVersion="0.1.2")
    build = tmp_path / "build"
    build.mkdir()
    name = request["identity"]["artifactNamePascal"]
    for platform in ("darwin", "win32"):
        for arch in ("arm64", "x64"):
            native = "macos" if platform == "darwin" else "windows"
            metadata = {"platform": native, "arch": arch, "commit": request["commit"], "request": request,
                        "identity": request["identity"]["appId" if platform == "darwin" else "msixAppIdWithOrg"],
                        "version": request["version" if platform == "darwin" else "windowsVersion"]}
            if receiver:
                metadata["receiverProtocol"] = 1
            if platform == "darwin":
                metadata["teamId"] = "ABCDEFGHIJ"
                metadata["filename"] = f"{name}-0.0.7-mac-{arch}.zip"
                files = [f"{name}-0.0.7-mac-{arch}.{suffix}" for suffix in ("zip", "dmg", "zip.blockmap", "dmg.blockmap")]
                for file in files:
                    (build / file).write_bytes(f"native transport fixture, not signed: {file}".encode())
            else:
                metadata.update(publisher="CN=Fixture", applicationId=request["identity"]["appNamePascal"])
                files = [f"{name}-0.0.7-win-{arch}.msix"]
                stamp = {"commit": request["commit"], "source": "channel-build", "channelBuild": request}
                with zipfile.ZipFile(build / files[0], "w") as package:
                    package.writestr("AppxManifest.xml", '<Package><Identity Name="' + metadata["identity"]
                                     + f'" Publisher="CN=Fixture" Version="0.0.7.0" ProcessorArchitecture="{arch}"/>'
                                     + '<Applications><Application Id="' + metadata["applicationId"] + '"/></Applications></Package>')
                    package.writestr("app/resources/install-stamp.json", json.dumps(stamp))
            metadata_name = f"metadata-{native}-{arch}.json"
            (build / metadata_name).write_text(json.dumps(metadata), encoding="utf-8")
            handoff.stage_channel_build(request, f"{platform}-{arch}", build, [*files, metadata_name])
    bundle_name = f"{name}-0.0.7.0-win.msixbundle"
    with zipfile.ZipFile(build / bundle_name, "w") as archive:
        archive.writestr("AppxMetadata/AppxBundleManifest.xml", '<Bundle><Identity Name="'
                         + request["identity"]["msixAppIdWithOrg"] + '" Publisher="CN=Fixture" Version="0.0.7.0"/>'
                         + '<Packages><Package Type="application" Architecture="arm64"/>'
                         + '<Package Type="application" Architecture="x64"/></Packages></Bundle>')
    handoff.stage_channel_build(request, "windows-universal", build, [bundle_name])
    prefix = handoff.channel_prefix(request)
    r2_server.store[scope.key(prefix + "request.json")] = (canonical_json(request), '"request"')
    return request, build


def test_channel_handoff_binds_full_request_and_feed_bytes(tmp_path, r2_server, staged_channel):
    request, build = staged_channel
    digest = hashlib.sha256(canonical_json(request)).hexdigest()
    assert channel_publish.read_request(request["buildId"], digest, request["publicBase"], request["repository"]) == request
    with pytest.raises(ValueError, match="SHA256|digest"):
        channel_publish.read_request(request["buildId"], "f" * 64, request["publicBase"], request["repository"])
    fetched = tmp_path / "fetched"
    handoff.fetch_channel_build(request, list(channel_publish.NATIVE_LEGS), fetched, public_base=request["publicBase"])
    needs = {name: {"result": "success"} for name in channel_publish.REQUIRED_JOBS}
    manifest, feeds = channel_publish.assemble(request, fetched, needs=needs)
    assert {(p["platform"], p["arch"]) for p in manifest["packages"]} == {
        (platform, arch) for platform in ("darwin", "win32") for arch in ("arm64", "x64")}
    xml = ET.parse(next(p for p in feeds if p.suffix == ".appinstaller")).getroot()
    assert xml.find("{*}UpdateSettings") is None
    assert xml.find("{*}MainBundle").get("Name") == request["identity"]["msixAppIdWithOrg"]
    feed = hermes_yaml.safe_load(next(p for p in feeds if p.suffix == ".yml").read_text(encoding="utf-8"))
    assert feed["version"] == request["version"]
    for file in feed["files"]:
        filename = file["url"].rsplit("/", 1)[-1]
        assert file["size"] == (build / filename).stat().st_size
    changed = copy.deepcopy(request)
    changed["bundleEnv"]["HERMES_DATA_DIR_SUFFIX"] = "other packaging input"
    with pytest.raises(ValueError, match="identity"):
        handoff.fetch_channel_build(changed, ["win32-x64"], tmp_path / "wrong", public_base=request["publicBase"])
    assert not (tmp_path / "wrong").exists()
    for name in channel_publish.REQUIRED_JOBS:
        for result in ("failure", "skipped", "cancelled", None):
            bad = copy.deepcopy(needs)
            if result is None:
                del bad[name]
            else:
                bad[name]["result"] = result
            with pytest.raises(ValueError, match=name):
                channel_publish.assemble(request, fetched, needs=bad)
    receipt_path = fetched / "handoff-win32-x64.json"
    receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
    missing = {**receipt, "files": [row for row in receipt["files"] if not row["path"].startswith("metadata-")]}
    receipt_path.write_text(json.dumps(missing), encoding="utf-8")
    with pytest.raises(ValueError, match="omits required"):
        channel_publish.assemble(request, fetched, needs=needs)
    receipt_path.write_text(json.dumps(receipt), encoding="utf-8")
    metadata = fetched / "metadata-windows-x64.json"
    metadata.write_text("{}", encoding="utf-8")
    with pytest.raises(ValueError, match="receipt"):
        channel_publish.assemble(request, fetched, needs=needs)

def test_pinned_xml_retains_legacy_automatic_policy(tmp_path):
    from scripts.bundles.release_artifacts import write_appinstaller
    for policy in ("automatic", "pinned"):
        out = tmp_path / f"{policy}.appinstaller"
        write_appinstaller(out, identity="Fixture.App", publisher="CN=Fixture", version="0.0.7.0",
                           self_uri="https://archive.example/build/stable.appinstaller",
                           artifact_uri="https://archive.example/build/app.msixbundle", update_policy=policy)
        xml = ET.parse(out).getroot()
        assert (xml.find("{*}UpdateSettings/{*}OnLaunch") is not None) == (policy == "automatic")
        assert xml.find("{*}UpdateSettings/{*}ForceUpdateFromAnyVersion") is None
