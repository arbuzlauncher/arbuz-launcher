"""One private module cache per loaded plugin; shared Python modules stay shared."""
import contextlib
import importlib
import importlib.machinery
import os
import sys
import threading

_lock = threading.RLock()
_missing = object()


class _Source(importlib.machinery.SourceFileLoader):
    # A same-size library can be replaced within one timestamp tick. Use the
    # actual source on the first import of each plugin generation, not old pyc.
    def get_code(self, fullname):
        path = self.get_filename(fullname)
        return self.source_to_code(self.get_data(path), path)


class Scope:
    def __init__(self, local, shared, entry, sdk):
        self.local = os.path.realpath(local)
        self.shared = shared
        self.names = {entry, sdk, "arbuz"}
        self.modules = {}
        # A scope lasts one plugin generation. A fresh load rediscovers the
        # library contents, including namespace packages and extension modules.
        self.roots = set()
        try:
            entries = os.listdir(self.local)
        except FileNotFoundError:
            entries = ()
        suffixes = importlib.machinery.all_suffixes()
        for name in entries:
            if os.path.isdir(os.path.join(self.local, name)):
                root = name
            else:
                root = next((name[:-len(s)] for s in suffixes if name.endswith(s)
                             and name[:-len(s)].isidentifier()), "")
            if root.isidentifier() and root != "__pycache__":
                self.roots.add(root)

    def owns(self, filename):
        if not filename:
            return False
        try:
            return os.path.commonpath((os.path.realpath(filename), self.local)) == self.local
        except (ValueError, TypeError):
            return False

    def find_spec(self, fullname, path=None, target=None):
        # Limit the override to this plugin's own library tree.
        search = [self.local] if path is None else [p for p in path if self.owns(p)]
        if not search:
            return None
        spec = importlib.machinery.PathFinder.find_spec(fullname, search)
        if spec and isinstance(spec.loader, importlib.machinery.SourceFileLoader):
            spec.loader = _Source(fullname, spec.origin)
        return spec

    @contextlib.contextmanager
    def enter(self):
        with _lock:
            if sys.meta_path and sys.meta_path[0] is self:
                yield
                return
            before = set(sys.modules)
            # Python consults sys.modules before any finder. Temporarily swap
            # whole private package trees, not just their root or the parent
            # package's already-imported children will come from the wrong copy.
            masked = self.names | self.modules.keys() | {
                name for name in before if name.partition(".")[0] in self.roots
            }
            original = {key: sys.modules.get(key, _missing) for key in masked}
            for key in masked:
                sys.modules.pop(key, None)
            sys.modules.update(self.modules)
            paths = [root for root in (self.local, self.shared) if root not in sys.path]
            sys.path[:0] = paths
            sys.meta_path.insert(0, self)
            try:
                yield
            finally:
                # A namespace package may have no __file__.
                for name in (set(sys.modules) - before) | masked:
                    module = sys.modules.get(name)
                    if module is None:
                        continue
                    data = vars(module) if hasattr(module, "__dict__") else {}
                    if (name in masked or name.partition(".")[0] in self.roots or self.owns(data.get("__file__"))
                            or any(self.owns(p) for p in (data.get("__path__") or ()))):
                        self.modules[name] = module
                        saved = original.get(name, _missing)
                        if saved is _missing:
                            sys.modules.pop(name, None)
                        else:
                            sys.modules[name] = saved
                for name, saved in original.items():
                    if saved is not _missing:
                        sys.modules[name] = saved
                if self in sys.meta_path:
                    sys.meta_path.remove(self)
                for root in paths:
                    if root in sys.path:
                        sys.path.remove(root)
