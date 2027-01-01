"""Package one native release build and check its architecture before upload."""
import os
import plistlib
import re
import shutil
import struct
import subprocess
import tarfile
from pathlib import Path

tag = os.environ["GITHUB_REF_NAME"]
platform = os.environ["PLATFORM"]
if not re.fullmatch(r"v[0-9]+\.[0-9]+\.[0-9]+", tag):
    raise ValueError("Expected a version tag")

system, arch = platform.split("-")
binary = Path("target/release") / ("agentshell.exe" if system == "windows" else "agentshell")
out = Path("dist")
out.mkdir(exist_ok=True)
base = f"AgentShell-{tag}-{platform}"
with binary.open("rb") as file:
    header = file.read(64)
    if system == "windows":
        file.seek(struct.unpack_from("<I", header, 60)[0])
        if arch != "x64" or file.read(6) != b"PE\0\0\x64\x86":
            raise ValueError("Expected a Windows x64 PE executable")
        shutil.copyfile(binary, out / (base + ".exe"))
        shutil.copyfile("LICENSE", out / "AgentShell-LICENSE.txt")
    elif system == "linux":
        machine = {"x64": 62, "arm64": 183}[arch]
        if header[:6] != b"\x7fELF\x02\x01" or struct.unpack_from("<H", header, 18)[0] != machine:
            raise ValueError("Unexpected Linux ELF architecture")
        deps = subprocess.check_output(["ldd", binary], text=True)
        print(deps)
        if "not found" in deps:
            raise RuntimeError("Missing runtime libraries")
        with tarfile.open(out / (base + ".tar.gz"), "w:gz") as tar:
            tar.add(binary, arcname="AgentShell")
            tar.add("LICENSE", arcname="LICENSE")
    elif system == "macos":
        cpu = {"x64": "x86_64", "arm64": "arm64"}[arch]
        subprocess.run(["lipo", binary, "-verify_arch", cpu], check=True)
        app = Path("target/AgentShell.app")
        contents = app / "Contents"
        resources = contents / "Resources"
        resources.mkdir(parents=True, exist_ok=True)
        (contents / "MacOS").mkdir(exist_ok=True)
        shutil.copy2(binary, contents / "MacOS/AgentShell")
        shutil.copyfile("LICENSE", resources / "LICENSE")
        # ICNS containers can hold the existing 256px application PNG directly.
        png = Path("assets/app.png").read_bytes()
        (resources / "AgentShell.icns").write_bytes(
            struct.pack(">4sI4sI", b"icns", len(png) + 16, b"ic08", len(png) + 8) + png
        )
        (contents / "Info.plist").write_bytes(plistlib.dumps({
            "CFBundleExecutable": "AgentShell",
            "CFBundleIdentifier": "com.github.ctxiaoshi.AgentShell",
            "CFBundleIconFile": "AgentShell.icns",
            "CFBundleName": "AgentShell",
            "CFBundlePackageType": "APPL",
            "CFBundleShortVersionString": tag[1:],
            "CFBundleVersion": tag[1:],
            "NSHighResolutionCapable": True,
        }))
        subprocess.run(["codesign", "--force", "--sign", "-", app], check=True)
        subprocess.run(["codesign", "--verify", "--strict", app], check=True)
        subprocess.run(["ditto", "-c", "-k", "--keepParent", app, out / (base + ".zip")], check=True)
    else:
        raise ValueError("Unknown platform")
