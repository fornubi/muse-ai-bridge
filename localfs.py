"""Direct file access under one root folder on this computer.

The bridge runs on the same machine as your projects, so it reads and writes the
disk itself. Every path is resolved inside ROOT; anything that would leave it
(via '..', an absolute path, or a symlink) is refused.
"""

from __future__ import annotations

import shutil
from pathlib import Path

MAX_READ_CHARS = 20_000
MAX_WRITE_BYTES = 1_000_000


class FsError(Exception):
    """A file operation the bridge refuses, or that failed."""


def clean_path(raw) -> str:
    """Normalize a root-relative path. '' means the root itself.

    Rejects absolute paths, drive letters, '..' and NUL bytes.
    """
    if not isinstance(raw, str):
        raise FsError("path must be a string")
    if "\x00" in raw:
        raise FsError("invalid path")
    parts = [s for s in raw.strip().replace("\\", "/").split("/") if s not in ("", ".")]
    if any(s == ".." for s in parts):
        raise FsError("'..' is not allowed in paths")
    if parts and ":" in parts[0]:
        raise FsError("absolute paths are not allowed")
    return "/".join(parts)


class LocalFS:
    def __init__(self, root: str):
        self.root = Path(root).expanduser().resolve()
        if not self.root.is_dir():
            raise FsError(f"files root does not exist: {root}")

    def _full(self, rel_raw) -> Path:
        rel = clean_path(rel_raw)
        full = (self.root / rel).resolve() if rel else self.root
        # resolve() follows symlinks, so a link pointing outside the root is caught here.
        if full != self.root and self.root not in full.parents:
            raise FsError("path is outside the files root")
        return full

    def _require_inside(self, rel_raw) -> Path:
        if not clean_path(rel_raw):
            raise FsError("this needs a path inside the project folder, not the folder itself")
        return self._full(rel_raw)

    # -- CRUD ----------------------------------------------------------
    def list(self, path: str = "") -> list[dict]:
        p = self._full(path)
        if not p.is_dir():
            raise FsError(f"not a folder: {path or '/'}")
        entries = []
        for child in sorted(p.iterdir(), key=lambda c: (not c.is_dir(), c.name.lower())):
            try:
                st = child.stat()
            except OSError:
                continue
            entries.append({
                "name": child.name,
                "type": "dir" if child.is_dir() else "file",
                "size": st.st_size,
                "mtime": st.st_mtime,
            })
        return entries

    def read(self, path: str) -> tuple[str, int]:
        """Return (full_text, size_in_bytes). The agent cuts the text to MAX_READ_CHARS."""
        p = self._require_inside(path)
        if not p.exists():
            raise FsError(f"not found: {path}")
        if p.is_dir():
            raise FsError(f"{path} is a folder; use list")
        data = p.read_bytes()
        try:
            text = data.decode("utf-8")
        except UnicodeDecodeError:
            raise FsError(f"{path} is binary and cannot be shown")
        return text, len(data)

    def write(self, path: str, content: str) -> int:
        p = self._require_inside(path)
        data = content.encode("utf-8")
        if len(data) > MAX_WRITE_BYTES:
            raise FsError(f"content too large ({len(data)} bytes, max {MAX_WRITE_BYTES})")
        if p.is_dir():
            raise FsError(f"{path} is a folder")
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_bytes(data)
        return len(data)

    def mkdir(self, path: str) -> None:
        self._full(path).mkdir(parents=True, exist_ok=True)

    def move(self, src: str, dst: str) -> None:
        s = self._require_inside(src)
        d = self._require_inside(dst)
        if not s.exists():
            raise FsError(f"not found: {src}")
        if d.exists():
            raise FsError(f"destination already exists: {dst}")
        d.parent.mkdir(parents=True, exist_ok=True)
        shutil.move(str(s), str(d))

    def copy(self, src: str, dst: str) -> None:
        s = self._require_inside(src)
        d = self._require_inside(dst)
        if not s.exists():
            raise FsError(f"not found: {src}")
        if d.exists():
            raise FsError(f"destination already exists: {dst}")
        d.parent.mkdir(parents=True, exist_ok=True)
        if s.is_dir():
            shutil.copytree(s, d)
        else:
            shutil.copy2(s, d)

    def delete(self, path: str) -> None:
        p = self._require_inside(path)
        if not p.exists():
            raise FsError(f"not found: {path}")
        if p.is_dir() and not p.is_symlink():
            shutil.rmtree(p)
        else:
            p.unlink()

    def ping(self) -> None:
        self.list("")
