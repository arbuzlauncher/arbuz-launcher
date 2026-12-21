"""Private, SDK and shared module identity across callbacks; only temporary fixture files."""
import importlib
import sys
import tempfile
from pathlib import Path


def check(Scope):
    with tempfile.TemporaryDirectory() as tmp:
        base = Path(tmp)
        local, empty, shared = (base / x for x in ("private", "empty", "shared"))
        for path in (local, empty, shared):
            path.mkdir()
        # Two independent names / fresh scopes so import order really is tested both ways.
        for n, private_first in enumerate((True, False)):
            prefix = "arbuz_import_priority_fixture_" + str(n)
            pkg, mod = prefix + "_package", prefix + "_module"
            for root, value in ((local, "private"), (shared, "shared")):
                (root / (mod + ".py")).write_text("value = " + repr(value), encoding="utf-8")
                package = root / pkg
                package.mkdir()
                (package / "__init__.py").write_text("", encoding="utf-8")
                (package / "child.py").write_text("value = " + repr(value), encoding="utf-8")
            (shared / pkg / "sharedonly.py").write_text("value = 1", encoding="utf-8")
            a, b = [Scope(str(path), str(shared), prefix + entry, prefix + sdk)
                    for path, entry, sdk in ((empty, "_a", "_a_sdk"), (local, "_b", "_b_sdk"))]

            def read(scope, expected):
                with scope.enter():
                    simple = importlib.import_module(mod)
                    package = importlib.import_module(pkg)
                    child = importlib.import_module(pkg + ".child")
                    assert simple.value == child.value == expected
                    assert package.child is child
                    if expected == "private":
                        assert not hasattr(package, "sharedonly")
                        assert pkg + ".sharedonly" not in sys.modules
                        # Nested calls of the same plugin keep the current local objects.
                        with scope.enter():
                            assert importlib.import_module(pkg) is package
                    else:
                        assert importlib.import_module(pkg + ".sharedonly").value == 1
                    return simple, package, child

            try:
                first = read(b, "private") if private_first else None
                if private_first:
                    assert mod not in sys.modules and pkg not in sys.modules
                common = read(a, "shared")
                private = read(b, "private")
                assert not any(x is y for x, y in zip(common, private))
                if first:
                    assert all(x is y for x, y in zip(first, private))
                assert (sys.modules[mod], sys.modules[pkg], sys.modules[pkg + ".child"]) == common
                assert common[1].child is common[2]
                # A failed callback restores shared objects too, not just normal returns.
                try:
                    with b.enter():
                        assert importlib.import_module(pkg) is private[1]
                        raise ValueError("fixture")
                except ValueError:
                    pass
                assert read(a, "shared") == common and read(b, "private") == private
            finally:
                for key in list(sys.modules):
                    if key.startswith(prefix):
                        sys.modules.pop(key, None)


if __name__ == "__main__":
    import runpy
    check(runpy.run_path(str(Path(__file__).with_name("import_scope.py")))["Scope"])
    print("PASS private vs shared module priority, nested package, both orders and restoration")
