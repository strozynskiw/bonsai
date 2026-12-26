"""Start the pinned Linux CLI on the SSH host. See docs/ssh-workspace.md."""
import hashlib
import json
import os
from pathlib import Path
import platform
import stat
import sys


def require(condition, message):
    if not condition:
        raise ValueError(message)


def digest(stream):
    h = hashlib.sha256()
    for chunk in iter(lambda: stream.read(1024 * 1024), b""):
        h.update(chunk)
    return h.hexdigest()


def key(*parts):
    return hashlib.sha256(json.dumps(parts).encode()).hexdigest()


def private_directory(path):
    path.mkdir(mode=0o700, exist_ok=True)
    info = path.lstat()
    require(stat.S_ISDIR(info.st_mode) and info.st_uid == os.getuid() and not info.st_mode & 0o077,
            "Expected a private directory owned by this account")
    return path


def build_input(path):
    try:
        fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    except FileNotFoundError:
        return None
    with os.fdopen(fd, "rb") as stream:
        require(stat.S_ISREG(os.fstat(fd).st_mode), "Expected an ordinary Cargo input")
        return digest(stream)


def launch(profile):
    home = Path.home().resolve(strict=True)
    info = profile.lstat()
    require(stat.S_ISREG(info.st_mode) and info.st_uid == os.getuid() and not info.st_mode & 0o077,
            "Use a private profile owned by this account (chmod 600)")
    config = json.loads(profile.read_bytes())
    require(isinstance(config, dict) and set(config) == {"project", "binary", "sha256", "model", "port"},
            "Expected project, binary, sha256, model and port")
    project = Path(config["project"])
    binary = Path(config["binary"])
    require(project == project.resolve(strict=True) and binary.is_absolute(),
            "Use the physical project path and an absolute executable path")
    git = (project / ".git").lstat()
    require(stat.S_ISDIR(git.st_mode), "Use the root of an ordinary Git clone")
    state = home / ".bonsai-ssh"
    require(not project.is_relative_to(state) and all(
        not path.resolve().is_relative_to(project) for path in (profile, binary, state, Path(__file__))
    ), "Keep the launcher, binary, profile and state outside the project")
    port, model = config["port"], config["model"]
    require(type(port) is int and 1 <= port <= 65535 and isinstance(model, str) and model.strip(),
            "Choose a loopback port and model")
    token = os.environ.get("OPENAI_COMPATIBLE_API_KEY")
    require(token, "Supply OPENAI_COMPATIBLE_API_KEY for this login on the host")

    # Hash and execute the same open Linux executable, even across a package upgrade.
    with binary.open("rb") as executable:
        version = digest(executable)
        require(version == config["sha256"], "Executable changed. Review the installed build")
        # A replacement clone at the same path must not inherit trust or artifacts.
        identity = key(str(project), git.st_dev, git.st_ino, port)
        workspace = private_directory(private_directory(state) / identity)
        inputs = key(platform.machine(), version, build_input(project / "Cargo.toml"),
                     build_input(project / "Cargo.lock"))
        cache = private_directory(workspace / inputs)
        env = {
            "HOME": str(home), "PWD": str(project),
            "PATH": f"/usr/local/bin:/usr/bin:/bin:{home}/.cargo/bin",
            "LANG": "C.UTF-8", "TERM": os.environ.get("TERM", "xterm-256color"),
            "BONSAI_HOME": str(private_directory(workspace / "state")),
            "BONSAI_DOTENV": "0", "BONSAI_DISABLE_MODELS_FETCH": "1",
            "BONSAI_MEMORY_EMBEDDINGS": "off",
            "CARGO_HOME": str(private_directory(cache / "cargo")),
            "CARGO_TARGET_DIR": str(private_directory(cache / "target")),
            "OPENAI_COMPATIBLE_BASE_URL": f"http://127.0.0.1:{port}/v1",
            "OPENAI_COMPATIBLE_MODEL": model,
            "OPENAI_COMPATIBLE_API_KEY": token,
        }
        if os.environ.get("BONSAI_DISABLE_KEYRING") == "1":
            env["BONSAI_DISABLE_KEYRING"] = "1"
        os.chdir(project)
        os.execve(executable.fileno(), [str(binary)], env)


if __name__ == "__main__":
    if len(sys.argv) != 2 or sys.platform != "linux":
        sys.exit("On Linux run python3 -I ssh_workspace.py /path/to/workspace.json")
    os.umask(0o077)
    try:
        launch(Path(sys.argv[1]))
    except (OSError, ValueError, TypeError) as error:
        sys.exit(f"Cannot start SSH workspace. {error}")
