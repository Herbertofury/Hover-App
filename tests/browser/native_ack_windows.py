"""Disposable hosted Windows Chromium native acknowledgement; not product registration."""
from contextlib import contextmanager
import hashlib
import json
import os
import re
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time
import uuid


def require_disposable_runner():
    if (sys.platform != "win32" or os.environ.get("GITHUB_ACTIONS") != "true"
            or os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted"
            or os.environ.get("RUNNER_OS") != "Windows"
            or os.environ.get("RUNNER_ARCH") != "X64"):
        raise SystemExit("Native messaging fixture is restricted to disposable GitHub-hosted Windows x64 CI.")


def registry_exists(winreg, root, key, view):
    try:
        with winreg.OpenKey(root, key, 0, winreg.KEY_READ | view):
            return True
    except FileNotFoundError:
        return False


def assert_unregistered(host_name):
    import winreg

    chrome = r"SOFTWARE\Google\Chrome\NativeMessagingHosts"
    chromium = r"SOFTWARE\Chromium\NativeMessagingHosts"
    paths = [prefix + "\\" + host_name for prefix in (chrome, chromium)]
    views = (winreg.KEY_WOW64_32KEY, winreg.KEY_WOW64_64KEY)
    roots = (winreg.HKEY_CURRENT_USER, winreg.HKEY_LOCAL_MACHINE)
    for root in roots:
        for path in paths:
            for view in views:
                if registry_exists(winreg, root, path, view):
                    raise RuntimeError("Temporary native host identity unexpectedly already exists.")
    return paths, views, roots


@contextmanager
def registered_test_host(host_name, manifest_path):
    import winreg

    paths, views, roots = assert_unregistered(host_name)
    # Chromium documents the Chrome key as fallback. Only the unique leaf
    # is written in HKCU; no production host or HKLM write.
    key_path, view = paths[0], winreg.KEY_WOW64_64KEY
    owned = False
    try:
        with winreg.CreateKeyEx(winreg.HKEY_CURRENT_USER, key_path, 0,
                                winreg.KEY_READ | winreg.KEY_SET_VALUE | view) as key:
            if winreg.QueryInfoKey(key)[:2] != (0, 0):
                raise RuntimeError("Temporary key contains unrelated entries.")
            owned = True
            winreg.SetValueEx(key, "", 0, winreg.REG_SZ, str(manifest_path))
            if winreg.QueryValueEx(key, "") != (str(manifest_path), winreg.REG_SZ):
                raise RuntimeError("Temporary host registry readback mismatch.")
        yield
    finally:
        if owned:
            with winreg.OpenKey(winreg.HKEY_CURRENT_USER, key_path, 0,
                                winreg.KEY_READ | view) as key:
                subkeys, values, _ = winreg.QueryInfoKey(key)
                if subkeys != 0 or values > 1:
                    raise RuntimeError("Temporary key changed; refusing unrelated registry deletion.")
                if values == 1 and winreg.QueryValueEx(key, "") != (str(manifest_path), winreg.REG_SZ):
                    raise RuntimeError("Temporary value changed; preserving it.")
            winreg.DeleteKeyEx(winreg.HKEY_CURRENT_USER, key_path, view, 0)
            for reg_root in roots:
                for path in paths:
                    for reg_view in views:
                        if registry_exists(winreg, reg_root, path, reg_view):
                            raise RuntimeError("Temporary native host still registered after cleanup.")


def launch_extension(browser, profile, extension):
    context = browser.launch_persistent_context(
        str(profile), channel="chromium", headless=True,
        args=["--disable-extensions-except=" + str(extension),
              "--load-extension=" + str(extension), "--disable-background-networking",
              "--disable-component-update", "--disable-sync", "--no-first-run",
              "--host-resolver-rules=MAP * ~NOTFOUND",
              "--no-default-browser-check"],
    )
    try:
        # No external page/media is opened. Abort page-level content requests.
        context.route(re.compile(r"^https?://"), lambda route: route.abort())
        workers = context.service_workers
        worker = workers[0] if workers else context.wait_for_event("serviceworker", timeout=20000)
        extension_id = worker.evaluate("chrome.runtime.id")
        if (not isinstance(extension_id, str) or len(extension_id) != 32
                or any(ch not in "abcdefghijklmnop" for ch in extension_id)
                or not worker.url.startswith("chrome-extension://" + extension_id + "/")):
            raise RuntimeError("Did not observe the actual loaded extension identity.")
        return context, worker, extension_id
    except BaseException:
        context.close()
        raise


def send(worker, host_name, message):
    return worker.evaluate(
        """({hostName, message}) => new Promise((resolve, reject) => {
          const timeout = setTimeout(() => reject(new Error('Native response timed out')), 12000);
          chrome.runtime.sendNativeMessage(hostName, message, response => {
            clearTimeout(timeout);
            const error = chrome.runtime.lastError?.message ?? null;
            resolve({ response: response ?? null, error });
          });
        })""",
        {"hostName": host_name, "message": message},
    )


def require_response(actual, accepted):
    if actual != {"response": {"ok": accepted, "accepted": accepted}, "error": None}:
        raise AssertionError("Actual native host acknowledgement did not match strict frame response.")


def require_browser_refusal(actual, expected_error):
    error = actual.get("error")
    if actual.get("response") is not None or not isinstance(error, str) or expected_error not in error.lower():
        raise AssertionError("Browser did not refuse native origin/registration for required reason.")


def require_host_exit(binary):
    # Never terminate arbitrary processes. Count only owned executable paths.
    script = r"""
$ErrorActionPreference = 'Stop'
$count = 0
foreach ($p in (Get-CimInstance Win32_Process -Filter "Name = 'hover-browser-host.exe'")) {
  if (-not $p.ExecutablePath) { throw 'Could not resolve host process executable path.' }
  if ([IO.Path]::GetFullPath($p.ExecutablePath) -ieq $env:HOVER_TEST_HOST_BINARY) { $count++ }
}
$count
"""
    deadline = time.monotonic() + 15
    env = {**os.environ, "HOVER_TEST_HOST_BINARY": str(binary)}
    while True:
        result = subprocess.run(
            ["pwsh", "-NoLogo", "-NoProfile", "-NonInteractive", "-Command", script],
            capture_output=True, text=True, check=True, timeout=8, env=env)
        if int(result.stdout.strip()) == 0:
            return
        if time.monotonic() >= deadline:
            raise AssertionError("Disposable one-shot native host did not exit.")
        time.sleep(0.25)


def main():
    require_disposable_runner()
    from playwright.sync_api import sync_playwright

    repo = Path(__file__).resolve().parents[2]
    binary = (repo / "target" / "release" / "hover-browser-host.exe").resolve(strict=True)
    if not binary.is_file():
        raise RuntimeError("Expected exact locally built native host executable.")
    print("Native host fixture SHA-256:", hashlib.sha256(binary.read_bytes()).hexdigest())
    host_name = "com.hover.preview.fixture_" + uuid.uuid4().hex
    request = {"type": "hover", "url": "https://hover-fixture.invalid/image.png?x=1&y=2"}
    # Ensure there is no pre-existing test host before any browser can call it.
    assert_unregistered(host_name)
    require_host_exit(binary)
    with tempfile.TemporaryDirectory(prefix="hover-native-ack-", dir=os.environ["RUNNER_TEMP"]) as folder:
        root = Path(folder)
        allowed_extension = root / "allowed-extension"
        denied_extension = root / "denied-extension"
        shutil.copytree(repo / "browser-extension", allowed_extension)
        shutil.copytree(repo / "browser-extension", denied_extension)
        manifest_path = root / "fixture-host.json"
        with sync_playwright() as p:
            allowed, worker, allowed_id = launch_extension(p.chromium, root / "allowed-profile", allowed_extension)
            try:
                require_browser_refusal(send(worker, host_name, request), "host not found")
                manifest_path.write_text(json.dumps({
                    "name": host_name, "description": "Disposable native acknowledgement fixture",
                    "path": str(binary), "type": "stdio",
                    "allowed_origins": [f"chrome-extension://{allowed_id}/"],
                }), encoding="utf-8")
                with registered_test_host(host_name, manifest_path):
                    require_response(send(worker, host_name, request), True)
                    for payload in ({"type": "hover", "url": "file:///C:/fixture.png"},
                                    {"type": "hover", "url": 42}, {**request, "extra": True}):
                        require_response(send(worker, host_name, payload), False)
                    oversized = send(worker, host_name, {
                        "type": "hover", "url": "https://hover-fixture.invalid/" + "x" * (1024 * 1024)})
                    if oversized["response"] is not None or not oversized["error"]:
                        raise AssertionError("Oversized native frame did not fail closed.")
                    exited = send(worker, host_name, {"type": "exit"})
                    if exited["response"] is not None or not exited["error"]:
                        raise AssertionError("Exit without reply did not terminate the one-shot host.")
                    require_response(send(worker, host_name, request), True)
                    require_host_exit(binary)
                    denied, other, denied_id = launch_extension(p.chromium, root / "denied-profile", denied_extension)
                    try:
                        if denied_id == allowed_id:
                            raise AssertionError("Expected distinct actual extension origin.")
                        require_browser_refusal(send(other, host_name, request), "forbidden")
                    finally:
                        denied.close()
                    require_response(send(worker, host_name, request), True)
                    require_host_exit(binary)
                require_browser_refusal(send(worker, host_name, request), "host not found")
            finally:
                allowed.close()
        require_host_exit(binary)
    print("PASS actual Chromium native host acknowledgement, frame refusal, allowed/rejected origin, and cleanup; no preview or production registration.")


if __name__ == "__main__":
    main()
