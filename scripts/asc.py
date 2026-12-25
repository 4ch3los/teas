#!/usr/bin/env python3
"""Minimal zero-dependency App Store Connect REST API helper for Teas TestFlight CI.

Uses Python 3 stdlib + `openssl` (ES256 JWT signing) so no third-party packages are needed.

Authentication via environment variables (or matching CLI flags):
  ASC_KEY_ID            App Store Connect API Key ID
  ASC_ISSUER_ID         App Store Connect Issuer ID
  ASC_PRIVATE_KEY_PATH  Path to AuthKey_<KEY_ID>.p8
  ASC_PRIVATE_KEY       Raw PEM contents of the .p8 key (used if ASC_PRIVATE_KEY_PATH is unset)

Subcommands:
  status         Check active TestFlight build expiration and compute the next CFBundleVersion
  fetch-profile  Download (or auto-create/renew) an active App Store provisioning profile
  distribute     Wait for an uploaded build to finish processing, set What's New, assign beta groups
"""

from __future__ import annotations

import argparse
import base64
import datetime as dt
import hashlib
import json
import os
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request
from typing import Any

API_BASE = "https://api.appstoreconnect.apple.com/v1"


def b64url(data: bytes) -> str:
    return base64.urlsafe_b64encode(data).rstrip(b"=").decode("ascii")


def _read_der_length(buf: bytes, idx: int) -> tuple[int, int]:
    first = buf[idx]
    idx += 1
    if first < 0x80:
        return first, idx
    num_bytes = first & 0x7F
    if num_bytes == 0 or idx + num_bytes > len(buf):
        raise ValueError("Invalid DER length")
    length = int.from_bytes(buf[idx : idx + num_bytes], "big")
    return length, idx + num_bytes


def der_ecdsa_to_raw(der: bytes, coord_size: int = 32) -> bytes:
    """Convert an ASN.1 DER ECDSA signature to raw r || s bytes for JWS ES256."""
    idx = 0
    if len(der) < 6 or der[idx] != 0x30:
        raise ValueError("Expected DER SEQUENCE")
    idx += 1
    seq_len, idx = _read_der_length(der, idx)
    if idx + seq_len != len(der):
        raise ValueError("DER SEQUENCE length mismatch")

    parts: list[bytes] = []
    for _ in range(2):
        if idx >= len(der) or der[idx] != 0x02:
            raise ValueError("Expected DER INTEGER")
        idx += 1
        int_len, idx = _read_der_length(der, idx)
        raw = der[idx : idx + int_len]
        idx += int_len
        raw = raw.lstrip(b"\x00")
        if len(raw) > coord_size:
            raise ValueError(f"ECDSA integer too large ({len(raw)} bytes)")
        parts.append(raw.rjust(coord_size, b"\x00"))
    return parts[0] + parts[1]


def sign_es256_jwt(key_id: str, issuer_id: str, key_path: str, ttl_seconds: int = 1080) -> str:
    now = int(time.time())
    header = {"alg": "ES256", "kid": key_id, "typ": "JWT"}
    payload = {
        "iss": issuer_id,
        "iat": now,
        "exp": now + ttl_seconds,
        "aud": "appstoreconnect-v1",
    }
    signing_input = (
        f"{b64url(json.dumps(header, separators=(',', ':')).encode())}."
        f"{b64url(json.dumps(payload, separators=(',', ':')).encode())}"
    ).encode("ascii")

    proc = subprocess.run(
        ["openssl", "dgst", "-sha256", "-sign", key_path],
        input=signing_input,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        check=False,
    )
    if proc.returncode != 0:
        raise RuntimeError(f"openssl signing failed: {proc.stderr.decode(errors='replace').strip()}")
    raw_sig = der_ecdsa_to_raw(proc.stdout, coord_size=32)
    return f"{signing_input.decode('ascii')}.{b64url(raw_sig)}"


def parse_iso8601(value: str) -> dt.datetime:
    # Handle trailing Z and fractional seconds across Python 3.9+
    s = value.strip()
    if s.endswith("Z"):
        s = s[:-1] + "+00:00"
    parsed = dt.datetime.fromisoformat(s)
    if parsed.tzinfo is None:
        parsed = parsed.replace(tzinfo=dt.timezone.utc)
    return parsed.astimezone(dt.timezone.utc)


class AscError(RuntimeError):
    def __init__(self, status: int, message: str, body: Any = None):
        super().__init__(f"App Store Connect API error (HTTP {status}): {message}")
        self.status = status
        self.body = body


class AscClient:
    def __init__(self, key_id: str, issuer_id: str, key_path: str):
        self.key_id = key_id
        self.issuer_id = issuer_id
        self.key_path = key_path
        self._token: str | None = None
        self._token_created = 0.0

    def _get_token(self) -> str:
        # Refresh every 14 minutes (tokens live 18 minutes).
        if self._token is None or (time.time() - self._token_created) > 840:
            self._token = sign_es256_jwt(self.key_id, self.issuer_id, self.key_path)
            self._token_created = time.time()
        return self._token

    def request(
        self,
        method: str,
        path: str,
        params: dict[str, str] | None = None,
        body: dict[str, Any] | None = None,
        retries: int = 4,
    ) -> dict[str, Any]:
        url = path if path.startswith("http") else f"{API_BASE}{path}"
        if params:
            sep = "&" if "?" in url else "?"
            url = f"{url}{sep}{urllib.parse.urlencode(params)}"

        data = json.dumps(body).encode("utf-8") if body is not None else None

        for attempt in range(retries + 1):
            req = urllib.request.Request(url, data=data, method=method)
            req.add_header("Authorization", f"Bearer {self._get_token()}")
            req.add_header("Accept", "application/json")
            if data is not None:
                req.add_header("Content-Type", "application/json")

            try:
                with urllib.request.urlopen(req, timeout=30) as resp:
                    raw = resp.read()
                    if not raw:
                        return {}
                    return json.loads(raw.decode("utf-8"))
            except urllib.error.HTTPError as exc:
                raw_err = exc.read().decode("utf-8", errors="replace")
                parsed: Any = None
                msg = raw_err.strip() or exc.reason
                try:
                    parsed = json.loads(raw_err)
                    errs = parsed.get("errors")
                    if isinstance(errs, list) and errs:
                        msg = "; ".join(
                            f"{e.get('code', '')}: {e.get('title', '')} — {e.get('detail', '')}".strip(" —:")
                            for e in errs
                        )
                except Exception:
                    pass

                if exc.code in (429, 500, 502, 503, 504) and attempt < retries:
                    wait = min(30, 2 ** (attempt + 1))
                    print(f"Transient HTTP {exc.code}, retrying in {wait}s...", file=sys.stderr)
                    time.sleep(wait)
                    continue
                raise AscError(exc.code, msg, parsed) from None
            except urllib.error.URLError as exc:
                if attempt < retries:
                    wait = min(30, 2 ** (attempt + 1))
                    print(f"Network error ({exc.reason}), retrying in {wait}s...", file=sys.stderr)
                    time.sleep(wait)
                    continue
                raise RuntimeError(f"Network error calling {url}: {exc.reason}") from None

        raise RuntimeError(f"Exhausted retries calling {url}")

    def get_app(self, bundle_id: str) -> dict[str, Any]:
        res = self.request("GET", "/apps", {"filter[bundleId]": bundle_id, "limit": "50"})
        for app in res.get("data", []):
            if app.get("attributes", {}).get("bundleId") == bundle_id:
                return app
        raise RuntimeError(
            f"No App Store Connect app found with bundleId '{bundle_id}'. "
            "Create the app record in App Store Connect first."
        )


def parse_build_int(version_str: str) -> int:
    head = (version_str or "").strip().split(".")[0]
    try:
        return int(head)
    except ValueError:
        return 0


def write_github_outputs(path: str, values: dict[str, Any]) -> None:
    with open(path, "a", encoding="utf-8") as fh:
        for k, v in values.items():
            s = str(v).replace("\n", " ")
            fh.write(f"{k}={s}\n")


def append_summary(path: str, text: str) -> None:
    with open(path, "a", encoding="utf-8") as fh:
        fh.write(text)
        if not text.endswith("\n"):
            fh.write("\n")


def cmd_status(client: AscClient, args: argparse.Namespace) -> int:
    app = client.get_app(args.bundle_id)
    app_id = app["id"]
    now = dt.datetime.now(dt.timezone.utc)

    res = client.request(
        "GET",
        "/builds",
        {
            "filter[app]": app_id,
            "include": "preReleaseVersion",
            "sort": "-uploadedDate",
            "limit": "200",
        },
    )
    included_prv: dict[str, str] = {}
    for inc in res.get("included", []):
        if inc.get("type") == "preReleaseVersions":
            included_prv[inc["id"]] = inc.get("attributes", {}).get("version", "")

    builds = res.get("data", [])
    highest_for_short = 0
    highest_any = 0
    best_active: tuple[dt.datetime, dict[str, Any], str] | None = None

    for b in builds:
        attrs = b.get("attributes", {})
        bver = str(attrs.get("version", ""))
        bnum = parse_build_int(bver)
        prv_id = ((b.get("relationships") or {}).get("preReleaseVersion") or {}).get("data", {})
        short_ver = included_prv.get(prv_id.get("id", ""), "") if isinstance(prv_id, dict) else ""

        if bnum > highest_any:
            highest_any = bnum
        if not args.short_version or short_ver == args.short_version:
            if bnum > highest_for_short:
                highest_for_short = bnum

        state = attrs.get("processingState", "")
        expired = bool(attrs.get("expired", False))
        exp_str = attrs.get("expirationDate")
        if not expired and state in ("VALID", "PROCESSING") and exp_str:
            exp_dt = parse_iso8601(exp_str)
            if exp_dt > now:
                if best_active is None or exp_dt > best_active[0]:
                    best_active = (exp_dt, b, short_ver)

    next_build = max(args.min_build, highest_for_short + 1, highest_any + 1)

    if best_active is not None:
        exp_dt, active_b, active_short = best_active
        days_remaining = int((exp_dt - now).total_seconds() // 86400)
        active_version = f"{active_short} ({active_b['attributes'].get('version', '')})".strip()
        expiration_date = exp_dt.isoformat()
        needs_refresh = days_remaining <= args.refresh_days
    else:
        days_remaining = 0
        active_version = ""
        expiration_date = ""
        needs_refresh = True

    # Best-effort check on distribution certificate expiration so the maintainer gets early warning.
    cert_warning = ""
    try:
        certs = client.request(
            "GET",
            "/certificates",
            {"filter[certificateType]": "IOS_DISTRIBUTION,DISTRIBUTION", "limit": "50"},
        ).get("data", [])
        valid_expiries = []
        for c in certs:
            exp = c.get("attributes", {}).get("expirationDate")
            if exp:
                cdt = parse_iso8601(exp)
                if cdt > now:
                    valid_expiries.append(cdt)
        if not valid_expiries:
            cert_warning = "No non-expired Apple Distribution certificate found in App Store Connect."
        else:
            latest_cert = max(valid_expiries)
            cert_days = int((latest_cert - now).total_seconds() // 86400)
            if cert_days <= 30:
                cert_warning = (
                    f"Latest Apple Distribution certificate expires in {cert_days} days "
                    f"({latest_cert.date().isoformat()})."
                )
    except Exception as exc:
        print(f"Note: skipped certificate expiry check: {exc}", file=sys.stderr)

    out = {
        "app_id": app_id,
        "active_build": active_version,
        "expiration_date": expiration_date,
        "days_remaining": days_remaining,
        "needs_refresh": str(needs_refresh).lower(),
        "next_build_number": next_build,
        "cert_warning": cert_warning,
    }

    if args.github_output:
        write_github_outputs(args.github_output, out)

    if args.summary_file:
        lines = ["### TestFlight Status", ""]
        if active_version:
            lines.append(
                f"- **Active build:** `{active_version}` — expires `{expiration_date}` "
                f"(**{days_remaining} days** remaining)"
            )
        else:
            lines.append("- **Active build:** none")
        lines.append(f"- **Needs refresh (<= {args.refresh_days}d):** `{needs_refresh}`")
        lines.append(f"- **Next CFBundleVersion:** `{next_build}`")
        if cert_warning:
            lines.append(f"- **Warning:** {cert_warning}")
        append_summary(args.summary_file, "\n".join(lines) + "\n")

    if cert_warning:
        print(f"::warning::{cert_warning}", file=sys.stderr)

    print(json.dumps(out, indent=2))
    return 0


def cmd_fetch_profile(client: AscClient, args: argparse.Namespace) -> int:
    now = dt.datetime.now(dt.timezone.utc)

    # 1. Resolve exact Bundle ID resource.
    bids = client.request(
        "GET",
        "/bundleIds",
        {"filter[identifier]": args.bundle_id, "filter[platform]": "IOS", "limit": "50"},
    ).get("data", [])
    bid = next((b for b in bids if b.get("attributes", {}).get("identifier") == args.bundle_id), None)
    if bid is None:
        raise RuntimeError(
            f"Bundle ID '{args.bundle_id}' (iOS) not found in Apple Developer Portal / App Store Connect."
        )
    bid_id = bid["id"]

    # 2. Resolve the Apple Distribution certificate (matching --cert-sha1 if given).
    certs = client.request(
        "GET",
        "/certificates",
        {"filter[certificateType]": "IOS_DISTRIBUTION,DISTRIBUTION", "limit": "50"},
    ).get("data", [])
    wanted_sha1 = (args.cert_sha1 or "").replace(":", "").replace(" ", "").upper()
    matched_cert: dict[str, Any] | None = None
    best_exp: dt.datetime | None = None

    for c in certs:
        attrs = c.get("attributes", {})
        exp_str = attrs.get("expirationDate")
        if exp_str and parse_iso8601(exp_str) <= now:
            continue
        content_b64 = attrs.get("certificateContent", "")
        if wanted_sha1 and content_b64:
            der = base64.b64decode(content_b64)
            sha1 = hashlib.sha1(der).hexdigest().upper()
            if sha1 == wanted_sha1:
                matched_cert = c
                break
        elif not wanted_sha1:
            cdt = parse_iso8601(exp_str) if exp_str else now
            if best_exp is None or cdt > best_exp:
                best_exp = cdt
                matched_cert = c

    if matched_cert is None:
        if wanted_sha1:
            raise RuntimeError(
                f"No active Apple Distribution certificate in App Store Connect matched SHA-1 {wanted_sha1}."
            )
        raise RuntimeError("No active Apple Distribution certificate found in App Store Connect.")
    cert_id = matched_cert["id"]

    # 3. Look for an existing active IOS_APP_STORE profile for this bundleId + certificate.
    prof_res = client.request(
        "GET",
        "/profiles",
        {
            "filter[profileType]": "IOS_APP_STORE",
            "include": "bundleId,certificates",
            "limit": "200",
        },
    )
    stale_named_ids: list[str] = []
    chosen_profile: dict[str, Any] | None = None
    chosen_exp: dt.datetime | None = None

    for p in prof_res.get("data", []):
        rels = p.get("relationships", {})
        p_bid = ((rels.get("bundleId") or {}).get("data") or {}).get("id")
        if p_bid != bid_id:
            continue
        attrs = p.get("attributes", {})
        p_name = attrs.get("name", "")
        p_state = attrs.get("profileState", "")
        p_exp_str = attrs.get("expirationDate")
        p_exp = parse_iso8601(p_exp_str) if p_exp_str else now
        p_days = (p_exp - now).total_seconds() / 86400.0
        p_certs = {c["id"] for c in (rels.get("certificates") or {}).get("data", [])}

        if p_state == "ACTIVE" and cert_id in p_certs and p_days > args.min_days:
            if chosen_exp is None or p_exp > chosen_exp:
                chosen_exp = p_exp
                chosen_profile = p
        elif p_name == args.profile_name:
            stale_named_ids.append(p["id"])

    if chosen_profile is None:
        for old_id in stale_named_ids:
            print(f"Deleting stale provisioning profile {old_id} ({args.profile_name})...", file=sys.stderr)
            try:
                client.request("DELETE", f"/profiles/{old_id}")
            except AscError as exc:
                print(f"Warning: could not delete stale profile {old_id}: {exc}", file=sys.stderr)

        print(
            f"Creating new IOS_APP_STORE provisioning profile '{args.profile_name}' for {args.bundle_id}...",
            file=sys.stderr,
        )
        created = client.request(
            "POST",
            "/profiles",
            body={
                "data": {
                    "type": "profiles",
                    "attributes": {
                        "name": args.profile_name,
                        "profileType": "IOS_APP_STORE",
                    },
                    "relationships": {
                        "bundleId": {"data": {"type": "bundleIds", "id": bid_id}},
                        "certificates": {"data": [{"type": "certificates", "id": cert_id}]},
                    },
                }
            },
        )
        chosen_profile = created["data"]

    attrs = chosen_profile.get("attributes", {})
    raw_profile = base64.b64decode(attrs["profileContent"])
    out_dir = os.path.dirname(os.path.abspath(args.out))
    if out_dir:
        os.makedirs(out_dir, exist_ok=True)
    with open(args.out, "wb") as fh:
        fh.write(raw_profile)

    exp_str = attrs.get("expirationDate", "unknown")
    print(
        f"Wrote provisioning profile '{attrs.get('name', '')}' (expires {exp_str}) to {args.out}",
        file=sys.stderr,
    )
    return 0


def cmd_distribute(client: AscClient, args: argparse.Namespace) -> int:
    app = client.get_app(args.bundle_id)
    app_id = app["id"]

    deadline = time.time() + args.timeout
    build: dict[str, Any] | None = None
    last_state = "NOT_FOUND"

    print(
        f"Waiting for build {args.short_version} ({args.build_number}) to finish processing...",
        file=sys.stderr,
    )
    while time.time() < deadline:
        params = {
            "filter[app]": app_id,
            "filter[version]": str(args.build_number),
            "limit": "10",
        }
        if args.short_version:
            params["filter[preReleaseVersion.version]"] = args.short_version
        res = client.request("GET", "/builds", params)
        items = res.get("data", [])
        if items:
            build = items[0]
            state = build.get("attributes", {}).get("processingState", "")
            if state != last_state:
                print(f"Build {build['id']} processingState={state}", file=sys.stderr)
                last_state = state
            if state == "VALID":
                break
            if state in ("FAILED", "INVALID"):
                raise RuntimeError(
                    f"Build {args.short_version} ({args.build_number}) failed App Store processing "
                    f"(processingState={state}). Check App Store Connect for details."
                )
        time.sleep(args.poll_interval)
    else:
        raise RuntimeError(
            f"Timed out after {args.timeout}s waiting for build {args.short_version} "
            f"({args.build_number}) (last state: {last_state})."
        )

    assert build is not None
    build_id = build["id"]
    expiration = build.get("attributes", {}).get("expirationDate", "")

    # Set "What to Test" changelog (required for external groups, helpful for internal testers).
    whats_new = (args.whats_new or "").strip()
    if whats_new:
        locs = client.request("GET", f"/builds/{build_id}/betaBuildLocalizations", {"limit": "50"}).get(
            "data", []
        )
        en_loc = next((l for l in locs if l.get("attributes", {}).get("locale") == "en-US"), None)
        if en_loc:
            client.request(
                "PATCH",
                f"/betaBuildLocalizations/{en_loc['id']}",
                body={
                    "data": {
                        "type": "betaBuildLocalizations",
                        "id": en_loc["id"],
                        "attributes": {"whatsNew": whats_new},
                    }
                },
            )
        else:
            client.request(
                "POST",
                "/betaBuildLocalizations",
                body={
                    "data": {
                        "type": "betaBuildLocalizations",
                        "attributes": {"locale": "en-US", "whatsNew": whats_new},
                        "relationships": {
                            "build": {"data": {"type": "builds", "id": build_id}},
                        },
                    }
                },
            )
        print("Updated TestFlight 'What to Test' notes (en-US).", file=sys.stderr)

    # Assign to requested TestFlight beta groups (if any).
    requested_groups = [g.strip() for g in (args.beta_groups or "").split(",") if g.strip()]
    assigned: list[str] = []
    has_external = False

    if requested_groups:
        all_groups = client.request("GET", f"/apps/{app_id}/betaGroups", {"limit": "200"}).get("data", [])
        by_exact = {g.get("attributes", {}).get("name", ""): g for g in all_groups}
        by_lower = {k.lower(): v for k, v in by_exact.items()}

        for name in requested_groups:
            grp = by_exact.get(name) or by_lower.get(name.lower())
            if grp is None:
                avail = ", ".join(sorted(by_exact.keys())) or "(none)"
                raise RuntimeError(
                    f"TestFlight beta group '{name}' not found. Available groups: {avail}"
                )
            client.request(
                "POST",
                f"/betaGroups/{grp['id']}/relationships/builds",
                body={"data": [{"type": "builds", "id": build_id}]},
            )
            gname = grp["attributes"]["name"]
            assigned.append(gname)
            if not grp["attributes"].get("isInternalGroup", False):
                has_external = True
            print(f"Added build {build_id} to TestFlight group '{gname}'.", file=sys.stderr)

    if has_external:
        already_submitted = False
        try:
            sub = client.request("GET", f"/builds/{build_id}/betaAppReviewSubmission")
            if sub.get("data"):
                already_submitted = True
                state = sub["data"].get("attributes", {}).get("betaReviewState", "")
                print(f"Build already has Beta App Review submission (state={state}).", file=sys.stderr)
        except AscError as exc:
            if exc.status != 404:
                raise

        if not already_submitted:
            try:
                detail = client.request("GET", f"/builds/{build_id}/buildBetaDetail")
                ext_state = (detail.get("data") or {}).get("attributes", {}).get("externalBuildState", "")
                if ext_state in (
                    "WAITING_FOR_BETA_REVIEW",
                    "IN_BETA_REVIEW",
                    "BETA_APPROVED",
                    "READY_FOR_BETA_TESTING",
                    "IN_BETA_TESTING",
                ):
                    already_submitted = True
                    print(
                        f"Build externalBuildState={ext_state}; skipping Beta App Review submission.",
                        file=sys.stderr,
                    )
            except AscError as exc:
                print(f"Note: could not read buildBetaDetail: {exc}", file=sys.stderr)

        if not already_submitted:
            try:
                client.request(
                    "POST",
                    "/betaAppReviewSubmissions",
                    body={
                        "data": {
                            "type": "betaAppReviewSubmissions",
                            "relationships": {
                                "build": {"data": {"type": "builds", "id": build_id}},
                            },
                        }
                    },
                )
                print("Submitted build for TestFlight Beta App Review.", file=sys.stderr)
            except AscError as exc:
                # 409 can happen when Apple auto-submits upon adding to an external group,
                # another build is already in review, or Beta App Review contact details are missing.
                if exc.status == 409:
                    print(
                        f"::warning::Beta App Review submission returned HTTP 409: {exc}",
                        file=sys.stderr,
                    )
                else:
                    raise

    result = {
        "build_id": build_id,
        "short_version": args.short_version,
        "build_number": str(args.build_number),
        "expiration_date": expiration,
        "beta_groups": assigned,
        "submitted_for_external_review": has_external,
    }
    print(json.dumps(result, indent=2))
    return 0


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description="App Store Connect helper for Teas TestFlight CI")
    parser.add_argument("--key-id", default=os.environ.get("ASC_KEY_ID", ""))
    parser.add_argument("--issuer-id", default=os.environ.get("ASC_ISSUER_ID", ""))
    parser.add_argument("--key-file", default=os.environ.get("ASC_PRIVATE_KEY_PATH", ""))

    sub = parser.add_subparsers(dest="command", required=True)

    p_status = sub.add_parser("status", help="Check active TestFlight build & compute next build number")
    p_status.add_argument("--bundle-id", default=os.environ.get("TEAS_BUNDLE_ID", "me.kaifink.teas"))
    p_status.add_argument("--short-version", default="")
    p_status.add_argument("--min-build", type=int, default=1)
    p_status.add_argument("--refresh-days", type=int, default=21)
    p_status.add_argument("--github-output", default="")
    p_status.add_argument("--summary-file", default="")

    p_prof = sub.add_parser("fetch-profile", help="Fetch or renew IOS_APP_STORE provisioning profile")
    p_prof.add_argument("--bundle-id", default=os.environ.get("TEAS_BUNDLE_ID", "me.kaifink.teas"))
    p_prof.add_argument("--cert-sha1", default="")
    p_prof.add_argument("--min-days", type=int, default=7)
    p_prof.add_argument("--profile-name", default="Teas iOS App Store CI")
    p_prof.add_argument("--out", required=True)

    p_dist = sub.add_parser("distribute", help="Wait for build processing and distribute to TestFlight")
    p_dist.add_argument("--bundle-id", default=os.environ.get("TEAS_BUNDLE_ID", "me.kaifink.teas"))
    p_dist.add_argument("--short-version", required=True)
    p_dist.add_argument("--build-number", required=True)
    p_dist.add_argument("--whats-new", default="")
    p_dist.add_argument("--beta-groups", default="")
    p_dist.add_argument("--timeout", type=int, default=1500)
    p_dist.add_argument("--poll-interval", type=int, default=20)

    return parser


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    if not args.key_id or not args.issuer_id:
        print("ASC_KEY_ID and ASC_ISSUER_ID (or --key-id / --issuer-id) are required.", file=sys.stderr)
        return 2

    temp_key_path: str | None = None
    key_path = args.key_file
    if not key_path:
        raw_key = os.environ.get("ASC_PRIVATE_KEY", "")
        if not raw_key.strip():
            print("ASC_PRIVATE_KEY_PATH or ASC_PRIVATE_KEY (or --key-file) is required.", file=sys.stderr)
            return 2
        fd, temp_key_path = tempfile.mkstemp(prefix="asc_key_", suffix=".p8")
        try:
            os.chmod(temp_key_path, 0o600)
            with os.fdopen(fd, "w", encoding="utf-8") as fh:
                fh.write(raw_key)
                if not raw_key.endswith("\n"):
                    fh.write("\n")
        except Exception:
            os.unlink(temp_key_path)
            raise
        key_path = temp_key_path

    try:
        client = AscClient(args.key_id, args.issuer_id, key_path)
        if args.command == "status":
            return cmd_status(client, args)
        if args.command == "fetch-profile":
            return cmd_fetch_profile(client, args)
        if args.command == "distribute":
            return cmd_distribute(client, args)
        return 2
    finally:
        if temp_key_path and os.path.exists(temp_key_path):
            os.unlink(temp_key_path)


if __name__ == "__main__":
    try:
        sys.exit(main())
    except Exception as exc:
        print(f"error: {exc}", file=sys.stderr)
        sys.exit(1)
