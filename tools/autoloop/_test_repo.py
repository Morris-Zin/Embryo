"""In-memory snapshots of small test repositories, including the Git index."""

from dataclasses import dataclass
from pathlib import Path


@dataclass(frozen=True)
class RepoTemplate:
    directories: tuple[Path, ...]
    files: tuple[tuple[Path, bytes], ...]

    @classmethod
    def read(cls, root: Path) -> "RepoTemplate":
        directories = []
        files = []
        for path in sorted(root.rglob("*")):
            relative = path.relative_to(root)
            if path.is_dir():
                directories.append(relative)
            else:
                files.append((relative, path.read_bytes()))
        return cls(tuple(directories), tuple(files))

    def copy_to(self, root: Path) -> Path:
        root.mkdir(exist_ok=True)
        for directory in self.directories:
            (root / directory).mkdir()
        for path, content in self.files:
            (root / path).write_bytes(content)
        return root
