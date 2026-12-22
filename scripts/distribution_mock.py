"""The commands scripts/test_distribution.py puts on PATH in place of gh,
codesign, hdiutil and the rest: each a link to a launcher that imports this
module and runs `MockCommand`, which records the call in `$MOCK_ROOT/state.json`
and answers as the real command would.

Its own module, and kept light, because every mocked call starts a Python
process: imported, it is compiled once and read from its cached bytecode, and
modules only some commands need are loaded by those commands alone.
"""

import hashlib
import json
import os
import sys
from pathlib import Path

REPO = "riverai-org/river-pilot"
SHA = "a" * 40
TEAM = "TEAM123456"


def _shutil():
    import shutil

    return shutil


def _plistlib():
    import plistlib

    return plistlib


def _base64():
    import base64

    return base64


def _subprocess():
    import subprocess

    return subprocess


class MockCommand:
    def __init__(self):
        self.command = Path(sys.argv[0]).name
        self.args = sys.argv[1:]
        self.root = Path(os.environ["MOCK_ROOT"])
        self.state_path = self.root / "state.json"
        self.state = json.loads(self.state_path.read_text())
        self.state["calls"].append([self.command, *self.args])
        self.save()

    def save(self):
        self.state_path.write_text(json.dumps(self.state))

    def fail(self, message):
        self.save()
        print(message, file=sys.stderr)
        sys.exit(1)

    def option(self, name):
        return self.args[self.args.index(name) + 1]

    def run(self):
        getattr(self, f"run_{self.command}")()
        self.save()

    def _emit_api_response(self, status, body, req_id="MOCK-REQ-1234:ABCD", rl_rem="4999"):
        if "-i" in self.args:
            reason = {
                200: "OK",
                201: "Created",
                204: "No Content",
                401: "Unauthorized",
                403: "Forbidden",
                404: "Not Found",
                422: "Unprocessable Entity",
                500: "Internal Server Error",
                502: "Bad Gateway",
                503: "Service Unavailable",
            }.get(status, "Error")
            print(f"HTTP/2.0 {status} {reason}")
            if req_id is not None:
                print(f"X-Github-Request-Id: {req_id}")
            if rl_rem is not None:
                print(f"X-Ratelimit-Remaining: {rl_rem}")
            print("")
        if body:
            print(body)

    def _fail_api(self, status, message, body="", req_id="MOCK-REQ-ERR:9999", rl_rem="4998"):
        if status is not None:
            self._emit_api_response(status, body, req_id=req_id, rl_rem=rl_rem)
            if 200 <= status < 300:
                self.fail(message)
            self.fail(f"gh: {message} (HTTP {status})")
        self.fail(message)

    def _consume_injected_failure(self, endpoint, method):
        raw = os.environ.get("MOCK_GH_FAILURES", "")
        if not raw:
            return None
        if "gh_failures" not in self.state:
            self.state["gh_failures"] = json.loads(raw)
        remaining = []
        matched = None
        for item in self.state["gh_failures"]:
            if (
                matched is None
                and item.get("match", "") in endpoint
                and (not item.get("method") or item["method"] == method)
            ):
                matched = item
            else:
                remaining.append(item)
        if matched is not None:
            self.state["gh_failures"] = remaining
            self.save()
        return matched

    def run_gh_api(self):
        if os.environ.get("FAIL_API"):
            self._fail_api(500, "Internal Server Error")
        endpoint = next(arg for arg in self.args if arg.startswith("repos/"))
        method = "GET"
        if "--method" in self.args:
            method = self.option("--method")
        elif "-X" in self.args:
            method = self.option("-X")
        injected = self._consume_injected_failure(endpoint, method)
        if injected is not None and not injected.get("commit_before_fail"):
            self._fail_api(
                injected.get("status"),
                injected.get("message", "Injected failure"),
                body=injected.get("body", ""),
                req_id=injected.get("req_id", "MOCK-REQ-ERR:9999"),
                rl_rem=injected.get("rl_rem", "4998"),
            )
        if endpoint.endswith("/git/ref/heads/main"):
            self.api_main_ref(endpoint)
        elif "/compare/" in endpoint:
            self.api_compare(endpoint)
        elif "/releases/tags/" in endpoint:
            self.api_release_tag(endpoint)
        elif endpoint.endswith("/releases/latest"):
            latest_tag = self.state.get("latest")
            release = self.state["releases"].get(latest_tag) if latest_tag else None
            if release is None or release.get("draft"):
                self._fail_api(404, "Not Found", body='{"message":"Not Found"}')
            self._emit_api_response(200, json.dumps({"tag_name": latest_tag, **release}))
        elif endpoint.endswith("/releases") and method == "POST":
            self.api_create_release(injected_after=injected)
        elif (
            endpoint.split("/releases/")[-1].isdigit()
            and "/releases/assets/" not in endpoint
            and method != "PATCH"
        ):
            release_id = endpoint.rsplit("/", 1)[1]
            release = next(
                {"tag_name": tag, **item}
                for tag, item in self.state["releases"].items()
                if str(item["id"]) == release_id
            )
            self._emit_api_response(200, json.dumps(release))
        elif endpoint.split("?")[0].endswith("/releases"):
            from urllib.parse import parse_qs, urlsplit

            qs = parse_qs(urlsplit(endpoint).query)
            all_items = [
                {"tag_name": tag, **release}
                for tag, release in self.state["releases"].items()
            ]
            # Match GitHub's release list ordering: all drafts before published releases.
            all_items.sort(key=lambda item: (0 if item.get("draft") else 1))
            if "page" in qs:
                page = int(qs["page"][0])
                per_page = int(qs.get("per_page", ["100"])[0])
                start = (page - 1) * per_page
                page_items = all_items[start : start + per_page]
            else:
                page_items = all_items
            self._emit_api_response(200, json.dumps(page_items))
        elif "/releases/assets/" in endpoint:
            self.api_asset(endpoint.rsplit("/", 1)[1], injected_after=injected)
        elif method == "PATCH":
            self.api_promote_release(endpoint.rsplit("/", 1)[1])
        else:
            self.fail(f"Unexpected API request: {self.args}")

    def api_release_tag(self, endpoint):
        tag = endpoint.split("/releases/tags/")[1]
        release = self.state["releases"].get(tag)
        if release is None or release.get("draft"):
            self._fail_api(404, "Not Found", body='{"message":"Not Found"}')
        query = self.option("--jq") if "--jq" in self.args else None
        payload = {"tag_name": tag, **release}
        if query is None:
            self._emit_api_response(200, json.dumps(payload))
        elif query == ".body":
            print(release["body"])
        elif query == ".body | fromjson | .build_id":
            print(json.loads(release["body"])["build_id"])
        else:
            self.fail(f"Unexpected jq query: {query}")

    def api_compare(self, endpoint):
        if os.environ.get("FAIL_COMPARE"):
            self.fail("commit comparison unavailable")
        base, head = endpoint.split("/compare/")[1].split("...")
        assert head == SHA, endpoint
        statuses = json.loads(os.environ.get("MOCK_COMPARISONS", "{}"))
        status = "identical" if base == head else statuses.get(base, "ahead")
        ahead_map = json.loads(os.environ.get("MOCK_AHEAD_BY", "{}"))
        ahead_by = 0 if status == "identical" else ahead_map.get(base, 1)
        query = self.option("--jq") if "--jq" in self.args else None
        if query == "[.status, (.ahead_by // 0)] | @tsv":
            print(f"{status}\t{ahead_by}")
        elif query == ".status":
            print(status)
        elif query is None:
            self._emit_api_response(
                200, json.dumps({"status": status, "ahead_by": ahead_by})
            )
        else:
            print(status)

    def api_main_ref(self, endpoint):
        count = sum(
            call[0] == "gh" and endpoint in call for call in self.state["calls"]
        )
        sha = os.environ.get("MOCK_MAIN_SHA", SHA)
        if count > 1:
            sha = os.environ.get("MOCK_MAIN_SHA_AT_PROMOTION", sha)
        print(sha)

    def api_create_release(self, injected_after=None):
        fields = {}
        for index, flag in enumerate(self.args[:-1]):
            if flag in ("-f", "-F"):
                key, _, raw = self.args[index + 1].partition("=")
                fields[key] = Path(raw[1:]).read_text() if raw.startswith("@") else raw
        tag = fields["tag_name"]
        if tag in self.state["releases"]:
            self._fail_api(
                422,
                "Validation Failed (already_exists)",
                body='{"message":"Validation Failed"}',
            )
        release = {
            "id": len(self.state["releases"]) + 1,
            "tag_name": tag,
            "target_commitish": fields["target_commitish"],
            "draft": fields.get("draft") == "true",
            "prerelease": fields.get("prerelease") == "true",
            "body": fields["body"],
            "assets": [],
        }
        self.state["releases"][tag] = release
        if injected_after is not None:
            self._fail_api(
                injected_after.get("status"),
                injected_after.get("message", "Injected post-commit failure"),
                body=injected_after.get("body", ""),
                req_id=injected_after.get("req_id", "MOCK-REQ-COMMIT:5555"),
                rl_rem=injected_after.get("rl_rem", "4997"),
            )
        self._emit_api_response(201, json.dumps(release))

    def api_promote_release(self, release_id):
        if os.environ.get("FAIL_PROMOTION"):
            self.fail("promotion unavailable")
        release = next(
            item
            for item in self.state["releases"].values()
            if str(item["id"]) == release_id
        )
        release.update(json.loads(Path(self.option("--input")).read_text()))
        self._emit_api_response(200, json.dumps(release))

    def api_asset(self, asset_id, injected_after=None):
        if os.environ.get("FAIL_ASSET_DOWNLOAD"):
            self.fail("download interrupted")
        if "DELETE" in self.args:
            found = False
            for release in self.state["releases"].values():
                before = len(release["assets"])
                release["assets"] = [
                    asset for asset in release["assets"] if str(asset["id"]) != asset_id
                ]
                if len(release["assets"]) < before:
                    found = True
            if not found:
                self._fail_api(404, "Not Found", body='{"message":"Not Found"}')
            if injected_after is not None:
                self._fail_api(
                    injected_after.get("status"),
                    injected_after.get("message", "Injected post-delete failure"),
                    body=injected_after.get("body", ""),
                )
            self._emit_api_response(204, "")
        else:
            data = (self.root / f"asset-{asset_id}").read_bytes()
            if injected_after is not None:
                # Write partial bytes to stdout before failing to verify retries isolate output.
                sys.stdout.buffer.write(data[: max(1, len(data) // 2)])
                sys.stdout.buffer.flush()
                self._fail_api(
                    injected_after.get("status"),
                    injected_after.get("message", "read tcp: connection reset by peer"),
                    body=injected_after.get("body", ""),
                )
            sys.stdout.buffer.write(data)

    def _consume_injected_release_failure(self, subcmd, target):
        raw = os.environ.get("MOCK_GH_RELEASE_FAILURES", "")
        if not raw:
            return None
        if "gh_release_failures" not in self.state:
            self.state["gh_release_failures"] = json.loads(raw)
        remaining = []
        matched = None
        for item in self.state["gh_release_failures"]:
            if (
                matched is None
                and item.get("subcmd") == subcmd
                and item.get("match", "") in target
            ):
                matched = item
            else:
                remaining.append(item)
        if matched is not None:
            self.state["gh_release_failures"] = remaining
            self.save()
        return matched

    def run_gh(self):
        if os.environ.get("MOCK_READ_STDIN") and sys.stdin.read():
            self.fail("gh consumed installer source from stdin")
        if self.args[0] == "api":
            self.run_gh_api()
        elif self.args[:2] == ["release", "create"]:
            tag = self.args[2]
            injected = self._consume_injected_release_failure("create", tag)
            if injected is not None and not injected.get("commit_before_fail"):
                self.fail(injected["message"])
            if tag in self.state["releases"]:
                self.fail("HTTP 422: Validation Failed (already_exists)")
            self.state["releases"][tag] = {
                "id": len(self.state["releases"]) + 1,
                "tag_name": tag,
                "target_commitish": self.option("--target"),
                "draft": "--draft" in self.args,
                "body": Path(self.option("--notes-file")).read_text(),
                "assets": [],
            }
            if injected is not None:
                self.fail(injected["message"])
        elif self.args[:2] == ["release", "upload"]:
            tag = self.args[2]
            release = self.state["releases"][tag]
            path = Path(self.args[-1])
            clobber = "--clobber" in self.args
            injected = self._consume_injected_release_failure("upload", f"{tag}/{path.name}")
            if injected is not None and not injected.get("commit_before_fail"):
                if injected.get("starter_before_fail"):
                    self.state["next_asset"] += 1
                    aid = self.state["next_asset"]
                    release["assets"].append(
                        {
                            "id": aid,
                            "name": path.name,
                            "state": "starter",
                            "size": 0,
                            "url": f"https://api.github.com/repos/{REPO}/releases/assets/{aid}",
                        }
                    )
                self.fail(injected["message"])
            if any(asset["name"] == path.name for asset in release["assets"]):
                if clobber:
                    release["assets"] = [
                        asset
                        for asset in release["assets"]
                        if asset["name"] != path.name
                    ]
                else:
                    self.fail("HTTP 422: immutable asset already exists")
            self.state["next_asset"] += 1
            asset_id = self.state["next_asset"]
            data = path.read_bytes()
            if injected is not None and injected.get("partial_commit"):
                data = data[: len(data) // 2]
            (self.root / f"asset-{asset_id}").write_bytes(data)
            entry = {
                "id": asset_id,
                "name": path.name,
                "state": "uploaded",
                "size": len(data),
                "url": f"https://api.github.com/repos/{REPO}/releases/assets/{asset_id}",
            }
            if not os.environ.get("MOCK_OMIT_ASSET_DIGEST"):
                entry["digest"] = "sha256:" + hashlib.sha256(data).hexdigest()
            release["assets"].append(entry)
            if injected is not None:
                self.fail(injected["message"])
            if path.name.endswith(".sig") and os.environ.get("FAIL_SIGNATURE_UPLOAD"):
                release["assets"][-1]["state"] = "starter"
                self.fail("signature upload interrupted")
        elif self.args[:2] == ["release", "download"]:
            tag = self.args[2]
            release = self.state["releases"][tag]
            patterns = [
                self.args[index + 1]
                for index, arg in enumerate(self.args)
                if arg == "--pattern"
            ]
            out_dir = Path(self.option("--dir"))
            out_dir.mkdir(parents=True, exist_ok=True)
            injected = self._consume_injected_release_failure(
                "download", f"{tag}/{','.join(patterns)}"
            )
            if injected is not None:
                if injected.get("partial_download_before_fail"):
                    for asset in release["assets"]:
                        if asset["name"] in patterns:
                            dest = out_dir / asset["name"]
                            if dest.exists() and "--clobber" not in self.args:
                                self.fail(f"{dest} already exists (use `--clobber` to overwrite file)")
                            _shutil().copyfile(self.root / f"asset-{asset['id']}", dest)
                            break
                self.fail(injected["message"])
            for asset in release["assets"]:
                if asset["name"] in patterns:
                    dest = out_dir / asset["name"]
                    if dest.exists() and "--clobber" not in self.args:
                        self.fail(f"{dest} already exists (use `--clobber` to overwrite file)")
                    _shutil().copyfile(
                        self.root / f"asset-{asset['id']}",
                        dest,
                    )
        elif self.args[:2] == ["release", "edit"]:
            tag = self.args[2]
            injected = self._consume_injected_release_failure("edit", tag)
            if injected is not None:
                self.fail(injected["message"])
            self.state["releases"][tag]["draft"] = False
            if "--latest" in self.args:
                self.state["latest"] = tag
        elif self.args[:2] == ["attestation", "verify"]:
            if os.environ.get("FAIL_ATTESTATION"):
                self.fail("no matching attestations found")
            if self.option("--repo") != REPO:
                self.fail(f"unexpected attestation repo: {self.args}")
            expected_workflow = f"{REPO}/.github/workflows/river-pilot.yml"
            if (
                "--signer-workflow" not in self.args
                or self.option("--signer-workflow") != expected_workflow
            ):
                self.fail(f"unexpected attestation signer workflow: {self.args}")
            digest = hashlib.sha256(Path(self.args[2]).read_bytes()).hexdigest()
            attested = set()
            for release in self.state["releases"].values():
                if release.get("draft"):
                    continue
                for asset in release.get("assets", []):
                    if asset["name"] == "SHA256SUMS":
                        sums = (self.root / f"asset-{asset['id']}").read_text()
                        for line in sums.splitlines():
                            if "  " in line:
                                attested.add(line.split("  ", 1)[0])
            if digest not in attested:
                self.fail("artifact digest does not match any attested release asset")
        else:
            self.fail(f"Unexpected gh command: {self.args}")

    def run_curl(self):
        auth = None
        if "--config" in self.args and self.option("--config") == "-":
            config_text = sys.stdin.read()
            for line in config_text.splitlines():
                if "Authorization:" in line:
                    auth = line.split("Authorization:", 1)[1].strip().strip('"')
        elif os.environ.get("MOCK_READ_STDIN") and sys.stdin.read():
            self.fail("curl consumed installer source from stdin")

        if "--proto" not in self.args or self.option("--proto") != "=https":
            self.fail(f"curl must enforce --proto =https: {self.args}")
        if "--proto-redir" not in self.args or self.option("--proto-redir") != "=https":
            self.fail(f"curl must enforce --proto-redir =https: {self.args}")
        if "--tlsv1.2" not in self.args:
            self.fail(f"curl must enforce --tlsv1.2: {self.args}")

        url = self.args[-1]
        out_path = Path(self.option("-o")) if "-o" in self.args else None
        write_fmt = self.option("-w") if "-w" in self.args else None

        def respond(code, payload=b"", redirect_url=""):
            if out_path is not None and str(out_path) != "/dev/null" and code == 200:
                out_path.write_bytes(payload)
            if write_fmt is not None:
                text = write_fmt.replace("%{http_code}", str(code)).replace(
                    "%{redirect_url}", redirect_url
                )
                sys.stdout.write(text)
            elif code == 200:
                sys.stdout.buffer.write(payload)
            else:
                self.fail(f"curl HTTP {code} for {url}")

        if os.environ.get("FAIL_API") and url.startswith("https://api.github.com/"):
            respond(500)
            return
        if os.environ.get("MOCK_API_RATE_LIMIT") and url.startswith("https://api.github.com/"):
            respond(403)
            return

        private = bool(os.environ.get("MOCK_PRIVATE_REPO"))
        expected_token = os.environ.get("MOCK_TOKEN", "secret-token")

        latest_url = f"https://github.com/{REPO}/releases/latest"
        dl_prefix = f"https://github.com/{REPO}/releases/download/"
        api_tag_prefix = f"https://api.github.com/repos/{REPO}/releases/tags/"
        api_asset_prefix = f"https://api.github.com/repos/{REPO}/releases/assets/"

        if url == latest_url:
            if auth is not None:
                self.fail("public latest redirect must never carry Authorization")
            latest_tag = self.state.get("latest")
            if private or not latest_tag:
                respond(404)
                return
            respond(302, redirect_url=f"https://github.com/{REPO}/releases/tag/{latest_tag}")
        elif url.startswith(dl_prefix):
            if auth is not None:
                self.fail("public CDN download must never carry Authorization")
            if private:
                respond(404)
                return
            rest = url[len(dl_prefix) :]
            if "/" not in rest:
                respond(404)
                return
            tag, filename = rest.rsplit("/", 1)
            release = self.state["releases"].get(tag)
            if release is None or release.get("draft"):
                respond(404)
                return
            asset = next(
                (
                    item
                    for item in release.get("assets", [])
                    if item["name"] == filename and item.get("state") == "uploaded"
                ),
                None,
            )
            if asset is None:
                respond(404)
                return
            if os.environ.get("FAIL_ASSET_DOWNLOAD"):
                self.fail("download interrupted")
            respond(200, (self.root / f"asset-{asset['id']}").read_bytes())
        elif url.startswith(api_tag_prefix):
            if private and auth != f"Bearer {expected_token}":
                respond(404)
                return
            if auth is not None and auth != f"Bearer {expected_token}":
                respond(401)
                return
            tag = url[len(api_tag_prefix) :]
            release = self.state["releases"].get(tag)
            if release is None or release.get("draft"):
                respond(404)
                return
            respond(200, json.dumps(release).encode())
        elif url.startswith(api_asset_prefix):
            if private and auth != f"Bearer {expected_token}":
                respond(404)
                return
            if auth is not None and auth != f"Bearer {expected_token}":
                respond(401)
                return
            if os.environ.get("FAIL_ASSET_DOWNLOAD"):
                self.fail("download interrupted")
            asset_id = url[len(api_asset_prefix) :]
            asset_file = self.root / f"asset-{asset_id}"
            if not asset_file.is_file():
                respond(404)
                return
            respond(200, asset_file.read_bytes())
        else:
            self.fail(f"Unexpected curl URL: {url}")

    def run_security(self):
        if self.args[0] == "find-identity":
            print(f'1) ABC "Developer ID Application: Example Org ({TEAM})"')

    def run_uuidgen(self):
        print("mock-keychain-password")

    def run_ditto(self):
        if "-c" in self.args:
            Path(self.args[-1]).write_bytes(b"notarization zip")
        else:
            _shutil().copytree(self.args[0], self.args[1])

    def run_xcrun(self):
        if self.args[:1] == ["actool"]:
            source = Path(self.args[1])
            if not (source / "icon.json").is_file():
                self.fail("missing Icon Composer source")
            output = Path(self.option("--compile"))
            (output / "Assets.car").write_bytes(b"native icon catalog")
            Path(self.option("--output-partial-info-plist")).write_bytes(
                _plistlib().dumps({"CFBundleIconName": self.option("--app-icon")})
            )
            return
        if self.args[:2] == ["notarytool", "submit"]:
            fails = int(os.environ.get("MOCK_NOTARY_FAILS", "0"))
            tries = self.state.get("notary_tries", 0) + 1
            self.state["notary_tries"] = tries
            if tries <= fails:
                self.fail("Error: HTTP status code: 503. Transient Apple notary error")
            bad_json_fails = int(os.environ.get("MOCK_NOTARY_BAD_JSON_FAILS", "0"))
            if tries <= bad_json_fails:
                print("truncated non-json response")
                return
            status_override = os.environ.get("MOCK_NOTARY_STATUS")
            if status_override:
                print(json.dumps({"status": status_override, "id": "mock-sub-id"}))
                return
            newer = os.environ.get("MOCK_NEWER_PUBLICATION")
            if newer:
                build_id = "260929-dddddddd"
                if newer == "release":
                    channel_tag, release_tag = "river-pilot/latest", f"river-pilot/{build_id}"
                else:
                    channel_tag, release_tag = "river-pilot/main", f"river-pilot/main-{build_id}"
                self.state["releases"][channel_tag]["body"] = json.dumps(
                    {"build_id": build_id, "manifest_url": "newer-manifest"}
                )
                self.state["releases"][release_tag] = {
                    "id": 1000,
                    "draft": False,
                    "target_commitish": "d" * 40,
                    "assets": [],
                }
            print('{"status":"Accepted"}')
        elif os.environ.get("FAIL_NOTARIZATION"):
            self.fail("notarization rejected")

    def run_codesign(self):
        if self.args[:1] == ["-dv"]:
            # codesign -dv describes the signature on stderr.
            print("Identifier=ai.river.pilot", file=sys.stderr)
            team = os.environ.get("MOCK_APP_TEAM", TEAM)
            if team:
                print(f"TeamIdentifier={team}", file=sys.stderr)
            else:
                print("TeamIdentifier=not set", file=sys.stderr)
            return
        if "--test-requirement" in self.args:
            requirement = self.option("--test-requirement")
            if not requirement.startswith("="):
                self.fail(f"{requirement}: No such file or directory")
            if (
                TEAM not in requirement
                or "ai.river.pilot" not in requirement
            ):
                self.fail("missing identity requirement")
        if "--timestamp" in self.args:
            fails = int(os.environ.get("MOCK_CODESIGN_FAILS", "0"))
            target_suffix = os.environ.get("MOCK_CODESIGN_FAIL_SUFFIX", "")
            if not target_suffix or self.args[-1].endswith(target_suffix):
                tries = self.state.get("codesign_timestamp_tries", 0) + 1
                self.state["codesign_timestamp_tries"] = tries
                if tries <= fails:
                    self.fail("A timestamp was expected but was not found.")
        if os.environ.get("FAIL_CODESIGN"):
            self.fail("signature rejected")

    def run_SetFile(self):
        if self.args[:2] != ["-a", "C"]:
            self.fail(f"Unexpected SetFile command: {self.args}")
        self.state["volume_icon"] = self.args[-1] == self.state.get("mounted")

    def run_hdiutil(self):
        if self.args[:1] == ["attach"]:
            self.state["mounted"] = self.option("-mountpoint")
            return
        if self.args[:1] == ["detach"]:
            if self.state.pop("mounted", None) != self.args[1]:
                self.fail(f"{self.args[1]}: not mounted")
            return
        if self.args[:1] == ["convert"]:
            if self.option("-format") != "UDZO" or "mounted" in self.state:
                self.fail(f"Unexpected hdiutil convert: {self.args}")
            Path(self.option("-o")).write_bytes(Path(self.args[1]).read_bytes())
            return
        if self.args[:1] != ["create"]:
            self.fail(f"Unexpected hdiutil command: {self.args}")
        busy = int(os.environ.get("MOCK_HDIUTIL_BUSY", "0"))
        tries = self.state.get("hdiutil_tries", 0) + 1
        self.state["hdiutil_tries"] = tries
        if tries <= busy:
            self.fail("hdiutil: create failed - Resource busy")
        source = Path(self.option("-srcfolder"))
        self.state["image"] = {
            "volume": self.option("-volname"),
            "entries": sorted(entry.name for entry in source.iterdir()),
            "applications": os.readlink(source / " "),
            "app_build": _plistlib().loads(
                (source / "River Pilot.app" / "Contents" / "Info.plist").read_bytes()
            )["RiverPilotBuildID"],
        }
        Path(self.args[-1]).write_bytes(b"disk image")

    def run_sleep(self):
        pass

    def run_spctl(self):
        if os.environ.get("FAIL_SPCTL"):
            self.fail("Gatekeeper rejected app")

    def run_pnpm(self):
        if self.args[:4] != ["exec", "tauri", "signer", "sign"]:
            self.fail(f"Unexpected pnpm command: {self.args}")
        archive = Path(self.args[-1])
        signature = json.dumps(
            {
                "public_key": os.environ.get("MOCK_SIGNING_KEY", "fixture-key"),
                "digest": hashlib.sha256(archive.read_bytes()).hexdigest(),
            }
        )
        Path(f"{archive}.sig").write_text(
            _base64().b64encode(signature.encode()).decode() + "\n"
        )

    def run_minisign(self):
        try:
            signature = json.loads(Path(self.option("-x")).read_text())
        except Exception as error:
            self.fail(f"unreadable signature: {error}")
        key = (
            self.option("-P")
            if "-P" in self.args
            else Path(self.option("-p")).read_text().splitlines()[-1]
        )
        if signature["public_key"] != key:
            self.fail("signature does not match configured updater public key")
        message = self.option("-Vm") if "-Vm" in self.args else self.option("-m")
        if signature["digest"] != hashlib.sha256(Path(message).read_bytes()).hexdigest():
            self.fail("signature does not match archive")

    def run_git(self):
        if self.args != ["merge-base", "--is-ancestor", "HEAD", "origin/main"]:
            self.fail(f"Unexpected git command: {self.args}")
        if os.environ.get("MOCK_NOT_MAIN_ANCESTOR"):
            self.fail("selected commit is not on main")

    def run_plutil(self):
        data = Path(self.args[-1]).read_bytes()
        value = _plistlib().loads(data) if data.startswith(b"<?xml") else json.loads(data)
        for key in self.option("-extract").split("."):
            value = value[key]
        print(value)

    def run_uname(self):
        if self.args == ["-m"]:
            print(os.environ.get("MOCK_ARCH", "arm64"))
        else:
            print(os.environ.get("MOCK_KERNEL", "Darwin"))

    def run_systemctl(self):
        if "is-active" in self.args:
            active = Path(os.environ["HOME"]) / "daemon-active"
            sys.exit(0 if active.exists() else 3)

    def run_sw_vers(self):
        print(os.environ.get("MOCK_OS", "14.0"))

    def run_lipo(self):
        print(os.environ.get("MOCK_APP_ARCH", "arm64"))

    def run_pgrep(self):
        count = sum(call[0] == "pgrep" for call in self.state["calls"])
        running = os.environ.get("MOCK_RUNNING") == "yes" or (
            os.environ.get("MOCK_RUNNING") == "late" and count > 1
        )
        sys.exit(0 if running else 1)

    def run_mv(self):
        if os.environ.get("FAIL_INSTALL") and self.args[0].endswith("/stage/River Pilot.app"):
            self.fail("app rename failed")
        sys.exit(_subprocess().call(["/bin/mv", *self.args]))
