"""One-shot, guarded merge of the three original PR branches. No model execution."""
import json
import os
from pathlib import Path
import subprocess
import tempfile

manifest = json.loads(Path(".pr-reconcile/manifest.json").read_text())
upstream = manifest["upstream"]
branches = manifest["branches"]

def git(*args, env=None, data=None):
    return subprocess.check_output(["git", *args], env=env, input=data, text=True).strip()

git("fetch", "origin", "upstream/0.2.1-clean")
git("cat-file", "-e", upstream + "^{commit}")
git("merge-base", "--is-ancestor", upstream, "FETCH_HEAD")
git("config", "user.name", "LingXiFox")
git("config", "user.email", "198294627+LingXiFox@users.noreply.github.com")
refspecs = []
for entry in branches:
    branch, old = entry["branch"], entry["head"]
    ref = "refs/heads/" + branch
    actual = git("ls-remote", "origin", ref).split()[0]
    assert actual == old, f"Branch moved: {branch}, {actual}"
    git("fetch", "origin", ref)
    git("cat-file", "-e", old + "^{commit}")
    with tempfile.TemporaryDirectory() as folder:
        env = dict(os.environ, GIT_INDEX_FILE=str(Path(folder) / "index"))
        git("read-tree", upstream, env=env)
        for name in entry["files"]:
            source = Path(".pr-reconcile") / str(entry["n"]) / name
            original = git("ls-tree", upstream, "--", name)
            assert original, f"Missing upstream path: {name}"
            mode = original.split()[0]
            blob = git("hash-object", "-w", str(source))
            git("update-index", "--cacheinfo", f"{mode},{blob},{name}", env=env)
        tree = git("write-tree", env=env)
        changed = git("diff", "--name-only", upstream, tree).splitlines()
        assert sorted(changed) == sorted(entry["files"]), (branch, changed)
        git("diff", "--check", upstream, tree)
        commit = git("commit-tree", tree, "-p", old, "-p", upstream, "-m", entry["message"])
        assert git("rev-parse", commit + "^1") == old
        assert git("rev-parse", commit + "^2") == upstream
        print(f"#{entry['n']}: {old} -> {commit}; {len(changed)} intended files", flush=True)
        refspecs.append(commit + ":" + ref)
# A normal atomic push: if any branch has moved or is rejected, update none.
print(git("push", "--atomic", "origin", *refspecs))
