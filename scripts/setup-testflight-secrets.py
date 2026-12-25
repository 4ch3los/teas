#!/usr/bin/env python3
"""Interactive setup script for Teas TestFlight GitHub Actions secrets and variables.

Prompts for App Store Connect API credentials, Apple Distribution certificate (.p12),
optional provisioning profile (.mobileprovision), and TestFlight settings, validates each
input locally and live against the App Store Connect API, then writes them to GitHub using
the `gh` CLI.

Usage:
  scripts/setup-testflight-secrets.py
  scripts/setup-testflight-secrets.py --dry-run
  scripts/setup-testflight-secrets.py --repo owner/name
"""

from __future__ import annotations

import argparse
import base64
import datetime as dt
import getpass
import hashlib
import os
import plistlib
import re
import shlex
import shutil
import subprocess
import sys
import tempfile
from typing import Any

# Reuse the zero-dependency App Store Connect client from scripts/asc.py.
SCRIPT_DIR = os.path.dirname(os.path.abspath(__file__))
if SCRIPT_DIR not in sys.path:
    sys.path.insert(0, SCRIPT_DIR)
import asc  # noqa: E402

UUID_RE = re.compile(r"^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$")
KEY_ID_RE = re.compile(r"^[A-Z0-9]{8,16}$")
BUNDLE_ID_RE = re.compile(r"^[A-Za-z0-9-]+(\.[A-Za-z0-9-]+)+$")


def info(msg: str) -> None:
    print(f"  {msg}")


def ok(msg: str) -> None:
    print(f"  [OK] {msg}")


def warn(msg: str) -> None:
    print(f"  [WARN] {msg}")


def err(msg: str) -> None:
    print(f"  [ERROR] {msg}", file=sys.stderr)


def clean_path(raw: str) -> str:
    """Clean paths pasted or dragged into a terminal (quotes, escaped spaces, ~)."""
    text = raw.strip()
    if not text:
        return ""
    try:
        tokens = shlex.split(text)
        if len(tokens) == 1:
            text = tokens[0]
    except ValueError:
        text = text.strip("'\"")
    return os.path.abspath(os.path.expanduser(text))


def prompt_text(label: str, default: str = "", required: bool = True) -> str:
    suffix = f" [{default}]" if default else (" (optional, Enter to skip)" if not required else "")
    while True:
        val = input(f"{label}{suffix}: ").strip()
        if not val:
            if default:
                return default
            if not required:
                return ""
            err("Value is required.")
            continue
        return val


def prompt_yes_no(label: str, default: bool = False) -> bool:
    hint = "Y/n" if default else "y/N"
    while True:
        ans = input(f"{label} [{hint}]: ").strip().lower()
        if not ans:
            return default
        if ans in ("y", "yes"):
            return True
        if ans in ("n", "no"):
            return False
        err("Please answer y or n.")


def check_prereqs(dry_run: bool, repo_arg: str) -> str:
    if not shutil.which("openssl"):
        raise RuntimeError("`openssl` is required but was not found in PATH.")

    gh_path = shutil.which("gh")
    if not gh_path:
        if dry_run:
            warn("`gh` CLI not found in PATH (continuing because --dry-run is set).")
            return repo_arg or "(dry-run)"
        raise RuntimeError(
            "`gh` (GitHub CLI) is not installed. Install it with `brew install gh` and run `gh auth login`."
        )

    auth = subprocess.run(["gh", "auth", "status"], capture_output=True, text=True, check=False)
    if auth.returncode != 0:
        if dry_run:
            warn("`gh` is not authenticated (continuing because --dry-run is set).")
            return repo_arg or "(dry-run)"
        raise RuntimeError("`gh` is not authenticated. Run `gh auth login` first.")
    ok("GitHub CLI (`gh`) is authenticated.")

    if repo_arg:
        return repo_arg

    detected = subprocess.run(
        ["gh", "repo", "view", "--json", "nameWithOwner", "-q", ".nameWithOwner"],
        capture_output=True,
        text=True,
        check=False,
    )
    default_repo = detected.stdout.strip() if detected.returncode == 0 else ""
    repo = prompt_text("GitHub repository (owner/name)", default=default_repo, required=True)
    if "/" not in repo:
        raise RuntimeError(f"Invalid repository '{repo}'; expected 'owner/name'.")
    return repo


def validate_p8_file(path: str) -> str:
    if not os.path.isfile(path):
        raise ValueError(f"File not found: {path}")
    with open(path, "r", encoding="utf-8") as fh:
        content = fh.read().strip()
    if "BEGIN PRIVATE KEY" not in content or "END PRIVATE KEY" not in content:
        raise ValueError("File does not look like a PEM PKCS#8 private key (.p8).")
    proc = subprocess.run(
        ["openssl", "pkey", "-in", path, "-noout", "-text"],
        capture_output=True,
        text=True,
        check=False,
    )
    if proc.returncode != 0:
        raise ValueError(f"Invalid private key: {proc.stderr.strip()}")
    if "prime256v1" not in proc.stdout and "P-256" not in proc.stdout and "EC" not in proc.stdout:
        warn("Private key does not clearly report EC P-256; verifying with App Store Connect next.")
    return content + "\n"


def _run_pkcs12(args: list[str], password: str) -> subprocess.CompletedProcess[bytes]:
    env = os.environ.copy()
    env["P12_PASS"] = password
    proc = subprocess.run(
        ["openssl", "pkcs12", *args, "-passin", "env:P12_PASS"],
        capture_output=True,
        env=env,
        check=False,
    )
    if proc.returncode != 0:
        stderr_lower = proc.stderr.decode("utf-8", errors="replace").lower()
        # OpenSSL 3 needs -legacy for RC2/3DES .p12 files exported by macOS Keychain Access.
        if "unsupported" in stderr_lower or "legacy" in stderr_lower or "rc2" in stderr_lower:
            proc2 = subprocess.run(
                ["openssl", "pkcs12", "-legacy", *args, "-passin", "env:P12_PASS"],
                capture_output=True,
                env=env,
                check=False,
            )
            if proc2.returncode == 0:
                return proc2
    return proc


def decode_path_or_base64(raw: str, suffix: str) -> tuple[str, bool]:
    """Accept either a file path or a raw base64 string.

    Returns (file_path, is_temp). Caller must delete file_path when is_temp is True.
    """
    candidate_path = clean_path(raw)
    if candidate_path and os.path.isfile(candidate_path):
        return candidate_path, False

    compact = "".join(raw.split())
    if len(compact) >= 64:
        try:
            decoded = base64.b64decode(compact, validate=True)
        except Exception:
            decoded = b""
        if decoded:
            fd, tmp_path = tempfile.mkstemp(prefix="teas_setup_", suffix=suffix)
            try:
                os.chmod(tmp_path, 0o600)
                with os.fdopen(fd, "wb") as fh:
                    fh.write(decoded)
            except Exception:
                os.unlink(tmp_path)
                raise
            return tmp_path, True

    raise ValueError(f"Not an existing file or valid base64 data: {raw[:60]}")


def validate_p12(path: str, password: str) -> dict[str, Any]:
    if not os.path.isfile(path):
        raise ValueError(f"File not found: {path}")

    cert_proc = _run_pkcs12(["-in", path, "-clcerts", "-nokeys"], password)
    if cert_proc.returncode != 0:
        msg = cert_proc.stderr.decode("utf-8", errors="replace").strip()
        raise ValueError(f"Could not decrypt .p12 (wrong password or invalid file): {msg}")
    if b"BEGIN CERTIFICATE" not in cert_proc.stdout:
        raise ValueError("No leaf certificate found inside .p12.")

    key_proc = _run_pkcs12(["-in", path, "-nocerts", "-nodes"], password)
    if key_proc.returncode != 0 or b"PRIVATE KEY" not in key_proc.stdout:
        raise ValueError(
            "No private key found inside .p12. In Keychain Access, export from 'My Certificates' "
            "and verify the private key is attached under the certificate."
        )

    # Extract leaf certificate details.
    x509_info = subprocess.run(
        ["openssl", "x509", "-noout", "-subject", "-enddate", "-fingerprint", "-sha1"],
        input=cert_proc.stdout,
        capture_output=True,
        check=False,
    )
    if x509_info.returncode != 0:
        raise ValueError(
            f"Failed to inspect certificate in .p12: {x509_info.stderr.decode(errors='replace').strip()}"
        )
    x509_der = subprocess.run(
        ["openssl", "x509", "-outform", "DER"],
        input=cert_proc.stdout,
        capture_output=True,
        check=True,
    ).stdout

    subject = ""
    not_after_raw = ""
    for line in x509_info.stdout.decode("utf-8", errors="replace").splitlines():
        if line.startswith("subject="):
            subject = line[len("subject=") :].strip()
        elif line.startswith("notAfter="):
            not_after_raw = line[len("notAfter=") :].strip()

    sha1 = hashlib.sha1(x509_der).hexdigest().upper()

    if "Apple Distribution" not in subject and "iPhone Distribution" not in subject:
        raise ValueError(
            f"Certificate subject '{subject}' is not an Apple Distribution / iPhone Distribution "
            "certificate (do not use Apple Development or Developer ID Application for TestFlight)."
        )

    now = dt.datetime.now(dt.timezone.utc)
    exp_dt = dt.datetime.strptime(not_after_raw, "%b %d %H:%M:%S %Y %Z").replace(tzinfo=dt.timezone.utc)
    days_left = int((exp_dt - now).total_seconds() // 86400)
    if exp_dt <= now:
        raise ValueError(f"Certificate expired on {exp_dt.date().isoformat()}.")

    with open(path, "rb") as fh:
        p12_b64 = base64.b64encode(fh.read()).decode("ascii")

    return {
        "subject": subject,
        "sha1": sha1,
        "der": x509_der,
        "expires": exp_dt,
        "days_left": days_left,
        "b64": p12_b64,
    }


def validate_mobileprovision(path: str, bundle_id: str, cert_der: bytes | None) -> dict[str, Any]:
    if not os.path.isfile(path):
        raise ValueError(f"File not found: {path}")
    with open(path, "rb") as fh:
        raw = fh.read()

    plist_bytes: bytes | None = None
    if shutil.which("security"):
        proc = subprocess.run(["security", "cms", "-D", "-i", path], capture_output=True, check=False)
        if proc.returncode == 0 and proc.stdout:
            plist_bytes = proc.stdout

    if plist_bytes is None:
        start = raw.find(b"<?xml")
        end = raw.find(b"</plist>")
        if start != -1 and end != -1:
            plist_bytes = raw[start : end + len(b"</plist>")]

    if not plist_bytes:
        raise ValueError("Could not decode .mobileprovision CMS/plist payload.")

    profile = plistlib.loads(plist_bytes)
    now = dt.datetime.now(dt.timezone.utc)
    exp = profile.get("ExpirationDate")
    if isinstance(exp, dt.datetime):
        if exp.tzinfo is None:
            exp = exp.replace(tzinfo=dt.timezone.utc)
        if exp <= now:
            raise ValueError(f"Provisioning profile expired on {exp.date().isoformat()}.")
        days_left = int((exp - now).total_seconds() // 86400)
    else:
        days_left = 0

    ent = profile.get("Entitlements", {})
    if ent.get("get-task-allow") is True:
        raise ValueError("Provisioning profile has get-task-allow=true (Development profile, not App Store).")
    if profile.get("ProvisionedDevices"):
        raise ValueError("Provisioning profile lists ProvisionedDevices (Ad Hoc/Development, not App Store).")

    app_id = str(ent.get("application-identifier", ""))
    if not app_id.endswith(f".{bundle_id}") and not app_id.endswith(".*"):
        raise ValueError(
            f"Profile application-identifier '{app_id}' does not match bundle ID '{bundle_id}'."
        )

    dev_certs = profile.get("DeveloperCertificates", [])
    if cert_der is not None and dev_certs and cert_der not in dev_certs:
        raise ValueError(
            "Provisioning profile does not include the provided Apple Distribution certificate (.p12)."
        )

    return {
        "name": profile.get("Name", ""),
        "app_id": app_id,
        "days_left": days_left,
        "b64": base64.b64encode(raw).decode("ascii"),
    }


def gh_set_secret(repo: str, name: str, value: str) -> None:
    proc = subprocess.run(
        ["gh", "secret", "set", name, "--repo", repo],
        input=value,
        text=True,
        capture_output=True,
        check=False,
    )
    if proc.returncode != 0:
        raise RuntimeError(f"Failed to set secret {name}: {proc.stderr.strip()}")


def gh_set_variable(repo: str, name: str, value: str) -> None:
    proc = subprocess.run(
        ["gh", "variable", "set", name, "--repo", repo, "--body", value],
        text=True,
        capture_output=True,
        check=False,
    )
    if proc.returncode != 0:
        raise RuntimeError(f"Failed to set variable {name}: {proc.stderr.strip()}")


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Validate and upload Teas TestFlight secrets via `gh`.")
    parser.add_argument("--repo", default="", help="Target GitHub repository (owner/name)")
    parser.add_argument("--dry-run", action="store_true", help="Validate everything without modifying GitHub")
    parser.add_argument(
        "--skip-live-check",
        action="store_true",
        help="Skip live App Store Connect API checks (local format/crypto validation only)",
    )
    args = parser.parse_args(argv)

    print("=== Teas TestFlight GitHub Setup ===\n")
    repo = check_prereqs(args.dry_run, args.repo)
    ok(f"Target repository: {repo}\n")

    # 1. Bundle ID
    while True:
        bundle_id = prompt_text("iOS Bundle ID", default="me.kaifink.teas")
        if BUNDLE_ID_RE.match(bundle_id):
            break
        err("Bundle ID must be reverse-DNS format (e.g. me.kaifink.teas).")

    # 2. App Store Connect API Key
    print("\n--- 1/4 App Store Connect API Key ---")
    while True:
        key_id = prompt_text("ASC_KEY_ID (e.g. 2X9R4HXF34)").upper()
        if KEY_ID_RE.match(key_id):
            break
        err("Key ID should be 8-16 uppercase alphanumeric characters.")

    while True:
        issuer_id = prompt_text("ASC_ISSUER_ID (UUID)")
        if UUID_RE.match(issuer_id):
            break
        err("Issuer ID must be a valid UUID (xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx).")

    while True:
        p8_path = clean_path(prompt_text(f"Path to AuthKey_{key_id}.p8 (drag & drop works)"))
        try:
            p8_content = validate_p8_file(p8_path)
            ok(f"Valid .p8 private key: {p8_path}")
            break
        except ValueError as exc:
            err(str(exc))

    asc_client: asc.AscClient | None = None
    asc_can_manage_profiles = True
    asc_cert_sha1s: set[str] = set()
    asc_beta_groups: list[tuple[str, bool]] = []

    if not args.skip_live_check:
        info("Verifying App Store Connect API credentials...")
        asc_client = asc.AscClient(key_id, issuer_id, p8_path)
        app = asc_client.get_app(bundle_id)
        app_id = app["id"]
        app_name = app.get("attributes", {}).get("name", bundle_id)
        ok(f"Connected to App Store Connect — found app '{app_name}' (id: {app_id}).")

        # Fetch TestFlight beta groups for helpful prompting & validation.
        groups_res = asc_client.request("GET", f"/apps/{app_id}/betaGroups", {"limit": "200"})
        for g in groups_res.get("data", []):
            attrs = g.get("attributes", {})
            asc_beta_groups.append((attrs.get("name", ""), bool(attrs.get("isInternalGroup", False))))
        if asc_beta_groups:
            desc = ", ".join(
                f"{n} ({'internal' if internal else 'external'})" for n, internal in asc_beta_groups
            )
            ok(f"TestFlight beta groups: {desc}")
        else:
            warn("No TestFlight beta groups found yet (you can create them in App Store Connect).")

        # Check whether this key can access Certificates & Profiles (Admin role).
        try:
            certs_res = asc_client.request(
                "GET",
                "/certificates",
                {"filter[certificateType]": "IOS_DISTRIBUTION,DISTRIBUTION", "limit": "50"},
            )
            now = dt.datetime.now(dt.timezone.utc)
            for c in certs_res.get("data", []):
                attrs = c.get("attributes", {})
                exp = attrs.get("expirationDate")
                if exp and asc.parse_iso8601(exp) <= now:
                    continue
                content = attrs.get("certificateContent", "")
                if content:
                    asc_cert_sha1s.add(hashlib.sha1(base64.b64decode(content)).hexdigest().upper())
            # Also probe /profiles read permission.
            asc_client.request("GET", "/profiles", {"filter[profileType]": "IOS_APP_STORE", "limit": "1"})
            ok("API key has Certificates & Profiles access (automatic provisioning profile renewal enabled).")
        except asc.AscError as exc:
            if exc.status == 403:
                asc_can_manage_profiles = False
                warn(
                    "API key does not have Certificates & Profiles access (e.g. App Manager role). "
                    "You will need to provide IOS_PROVISIONING_PROFILE below."
                )
            else:
                raise

    # 3. Apple Distribution Certificate (.p12)
    print("\n--- 2/4 Apple Distribution Certificate (.p12) ---")
    while True:
        raw_p12 = prompt_text("Path to .p12 file OR base64 string (drag & drop works)")
        p12_password = getpass.getpass("IOS_DISTRIBUTION_CERT_PASSWORD (hidden): ")
        if not p12_password:
            err("Export password cannot be empty.")
            continue
        tmp_p12: str | None = None
        try:
            p12_path, is_tmp = decode_path_or_base64(raw_p12, ".p12")
            if is_tmp:
                tmp_p12 = p12_path
            p12_info = validate_p12(p12_path, p12_password)
            ok(f"Certificate: {p12_info['subject']}")
            ok(f"SHA-1: {p12_info['sha1']} (expires {p12_info['expires'].date().isoformat()}, {p12_info['days_left']}d left)")
            if p12_info["days_left"] <= 30:
                warn(f"Certificate expires in {p12_info['days_left']} days — consider renewing soon.")
            if asc_cert_sha1s and p12_info["sha1"] not in asc_cert_sha1s:
                warn(
                    "This certificate's SHA-1 was not found among active Distribution certificates "
                    "in App Store Connect. Make sure it belongs to the same Apple Developer team."
                )
                if not prompt_yes_no("Continue with this .p12 anyway?", default=False):
                    continue
            elif asc_cert_sha1s:
                ok("Certificate matches an active Apple Distribution certificate in App Store Connect.")
            break
        except ValueError as exc:
            err(str(exc))
        finally:
            if tmp_p12 and os.path.exists(tmp_p12):
                os.unlink(tmp_p12)

    # 4. Provisioning Profile (optional if API key has Admin access, required otherwise)
    print("\n--- 3/4 Provisioning Profile (.mobileprovision) ---")
    profile_info: dict[str, Any] | None = None
    profile_required = not asc_can_manage_profiles
    if not profile_required:
        info("Optional: leave blank so CI fetches/renews the App Store profile automatically via ASC API.")
    while True:
        raw_prof = prompt_text(
            "Path to App Store .mobileprovision OR base64 string",
            required=profile_required,
        )
        if not raw_prof:
            ok("Skipping static profile — CI will auto-fetch/renew via App Store Connect API.")
            break
        tmp_prof: str | None = None
        try:
            prof_path, is_tmp = decode_path_or_base64(raw_prof, ".mobileprovision")
            if is_tmp:
                tmp_prof = prof_path
            profile_info = validate_mobileprovision(prof_path, bundle_id, p12_info["der"])
            ok(
                f"Profile '{profile_info['name']}' matches {profile_info['app_id']} "
                f"and certificate ({profile_info['days_left']}d left)."
            )
            break
        except ValueError as exc:
            err(str(exc))
        finally:
            if tmp_prof and os.path.exists(tmp_prof):
                os.unlink(tmp_prof)

    # 5. Repository Variables
    print("\n--- 4/4 TestFlight Workflow Variables ---")
    known_group_names = {n for n, _ in asc_beta_groups}
    known_group_lower = {n.lower(): n for n in known_group_names}
    default_groups = (
        known_group_lower["teas"]
        if "teas" in known_group_lower
        else ("teas" if not known_group_names else "")
    )
    while True:
        beta_groups_raw = prompt_text(
            "TESTFLIGHT_BETA_GROUPS (comma-separated TestFlight group names)",
            default=default_groups,
            required=False,
        )
        if not beta_groups_raw:
            beta_groups = ""
            break
        parts = [p.strip() for p in beta_groups_raw.split(",") if p.strip()]
        if known_group_names:
            missing = [p for p in parts if p not in known_group_names and p.lower() not in known_group_lower]
            if missing:
                err(
                    f"Unknown group(s): {', '.join(missing)}. "
                    f"Available: {', '.join(sorted(known_group_names))}"
                )
                continue
            parts = [known_group_lower[p.lower()] for p in parts]
        beta_groups = ", ".join(parts)
        break

    while True:
        refresh_days = prompt_text("TESTFLIGHT_REFRESH_DAYS (rebuild when <= N days left)", default="21")
        if refresh_days.isdigit() and 1 <= int(refresh_days) <= 85:
            break
        err("Enter an integer between 1 and 85.")

    while True:
        non_exempt = prompt_text("TESTFLIGHT_NON_EXEMPT_ENCRYPTION (false/true)", default="false").lower()
        if non_exempt in ("false", "true"):
            break
        err("Enter 'false' or 'true'.")

    # Summary & confirmation
    secrets_to_set: dict[str, str] = {
        "ASC_KEY_ID": key_id,
        "ASC_ISSUER_ID": issuer_id,
        "ASC_PRIVATE_KEY": p8_content,
        "IOS_DISTRIBUTION_CERT_P12": p12_info["b64"],
        "IOS_DISTRIBUTION_CERT_PASSWORD": p12_password,
    }
    if profile_info is not None:
        secrets_to_set["IOS_PROVISIONING_PROFILE"] = profile_info["b64"]

    variables_to_set: dict[str, str] = {
        "TESTFLIGHT_BUNDLE_ID": bundle_id,
        "TESTFLIGHT_REFRESH_DAYS": refresh_days,
        "TESTFLIGHT_NON_EXEMPT_ENCRYPTION": non_exempt,
    }
    if beta_groups:
        variables_to_set["TESTFLIGHT_BETA_GROUPS"] = beta_groups

    print("\n=== Summary ===")
    print(f"Repository: {repo}")
    print("Secrets to set:")
    for name in secrets_to_set:
        print(f"  - {name}")
    print("Variables to set:")
    for name, val in variables_to_set.items():
        print(f"  - {name} = {val}")

    if args.dry_run:
        print("\nDry run complete — nothing was written to GitHub.")
        return 0

    print()
    if not prompt_yes_no(f"Write these secrets and variables to {repo}?", default=True):
        print("Aborted.")
        return 0

    for name, val in secrets_to_set.items():
        gh_set_secret(repo, name, val)
        ok(f"Set secret {name}")

    for name, val in variables_to_set.items():
        gh_set_variable(repo, name, val)
        ok(f"Set variable {name} = {val}")

    print("\nAll TestFlight secrets and variables are configured.")
    if prompt_yes_no("Trigger a test run of the TestFlight workflow now?", default=False):
        run = subprocess.run(
            ["gh", "workflow", "run", "testflight.yml", "--repo", repo],
            capture_output=True,
            text=True,
            check=False,
        )
        if run.returncode == 0:
            ok("Triggered testflight.yml — check progress with `gh run list --workflow testflight.yml`.")
        else:
            err(f"Could not trigger workflow: {run.stderr.strip()}")
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except KeyboardInterrupt:
        print("\nCancelled.", file=sys.stderr)
        sys.exit(130)
    except Exception as exc:
        err(str(exc))
        sys.exit(1)
