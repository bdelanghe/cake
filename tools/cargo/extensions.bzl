"""cake's tests as Bazel tests: a pinned Rust toolchain and the crates vendored by the Bazel client.

The client downloads and vendors everything, so the test action needs no network. Buildbarn's
workers have none.

rust_dist: rustc, cargo and rust-std of one Rust release for one platform, installed into
<repo>/sysroot by each component's own install.sh. A ROOT file marks the repository's root.

cargo_vendor: `cargo vendor --locked` of the workspace, run once by the client with the host's
cargo. It runs again when Cargo.lock or any member's Cargo.toml changes. A ROOT file marks it.
"""

RUST_VERSION = "1.100.1"
_DIST = "https://static.rust-lang.org/dist/2026-11-27/"

# From https://static.rust-lang.org/dist/channel-rust-1.100.1.toml (xz_hash).
_COMPONENTS = {
    "x86_64-unknown-linux-gnu": {
        "rustc": "e8e8f0a79da23a7526aea34f2da59e96ea8f51e4ef5e5a3831f71f41e63a495e",
        "cargo": "f0a81f7ea2e3238e85fadb3b9f5bc03111ed368697a04dd350567f6ed836d638",
        "rust-std": "27c6ff8ce7d6a968dc98c74e0c214a92a1e7b61d7c2b027189040bc649a4bdc1",
    },
    "aarch64-apple-darwin": {
        "rustc": "48a4996564c1abca4cc127fb6c4a074fa3f30a5a4e28541352410507dd994201",
        "cargo": "cac3f5071773bce283547d7077c6503762d416f30eaf6cfdb0fca7664bd1887f",
        "rust-std": "8095a1b29a4ea8cc9233515a47aacc7708c2ff79a5b9b914242ce4dff1627b84",
    },
}

_REPOS = {
    "x86_64-unknown-linux-gnu": "rust_linux_x86_64",
    "aarch64-apple-darwin": "rust_darwin_aarch64",
}

# Network is opt-in: these repos download only when the build names --config=cargo
# (which sets --repo_env=CAKE_CARGO_FETCH=1). Without it they are stubs whose ROOT
# fails to build with a message, so plain Bazel resolution never fetches Rust or crates.
# .bazelrc pins the value to 0 by default, so an inherited shell value cannot enable it.
_GATE = "CAKE_CARGO_FETCH"

def _stub(rctx, what):
    rctx.file("BUILD.bazel", """package(default_visibility = ["//visibility:public"])
genrule(
    name = "stub",
    outs = ["ROOT"],
    cmd = "echo '{what}: not fetched. Run with --config=cargo (it downloads the pinned Rust toolchain and the crates).' >&2; exit 1",
)
filegroup(name = "files", srcs = ["ROOT"])
""".format(what = what))

def _rust_dist_impl(rctx):
    if rctx.getenv(_GATE) != "1":
        _stub(rctx, "The Rust toolchain " + rctx.attr.triple)
        return
    triple = rctx.attr.triple
    sysroot = rctx.path("sysroot")
    for name, sha in _COMPONENTS[triple].items():
        stem = "{}-{}-{}".format(name, RUST_VERSION, triple)
        rctx.download_and_extract(
            url = _DIST + stem + ".tar.xz",
            sha256 = sha,
            output = "dl/" + name,
            stripPrefix = stem,
        )
        res = rctx.execute([
            "bash",
            "dl/{}/install.sh".format(name),
            "--prefix=" + str(sysroot),
            "--disable-ldconfig",
        ])
        if res.return_code != 0:
            fail("installing {} failed: {}".format(stem, res.stderr))
    rctx.delete("dl")
    rctx.file("ROOT", "")
    rctx.file("BUILD.bazel", """package(default_visibility = ["//visibility:public"])
exports_files(["ROOT"])
filegroup(name = "files", srcs = ["ROOT"] + glob(["sysroot/**"]))
""")

rust_dist = repository_rule(
    implementation = _rust_dist_impl,
    attrs = {"triple": attr.string(mandatory = True)},
)

def _cargo_vendor_impl(rctx):
    if rctx.getenv(_GATE) != "1":
        _stub(rctx, "The vendored crates")
        return
    cargo = rctx.path(Label("@{}//:ROOT".format(rctx.attr.host_toolchain))).dirname.get_child("sysroot").get_child("bin").get_child("cargo")
    ws = rctx.path(Label("@@//:Cargo.toml")).dirname
    rctx.watch(Label("@@//:Cargo.lock"))
    for m in rctx.attr.manifests:
        rctx.watch(m)
    res = rctx.execute(
        [cargo, "vendor", "--locked", "--versioned-dirs", "--manifest-path", str(ws.get_child("Cargo.toml")), str(rctx.path("vendor"))],
        environment = {"CARGO_HOME": str(rctx.path(".cargo-home")), "CARGO_TARGET_DIR": str(rctx.path(".target"))},
        quiet = True,
    )
    if res.return_code != 0:
        fail("cargo vendor failed: " + res.stderr)
    rctx.delete(".cargo-home")
    rctx.delete(".target")
    rctx.file("ROOT", "")
    rctx.file("BUILD.bazel", """package(default_visibility = ["//visibility:public"])
exports_files(["ROOT"])
filegroup(name = "files", srcs = ["ROOT"] + glob(["vendor/**"]))
""")

cargo_vendor = repository_rule(
    implementation = _cargo_vendor_impl,
    attrs = {
        "host_toolchain": attr.string(mandatory = True),
        "manifests": attr.label_list(allow_files = True),
    },
)

def _host_triple(os):
    if os.name.startswith("mac") and os.arch in ("aarch64", "arm64"):
        return "aarch64-apple-darwin"
    if os.name.startswith("linux") and os.arch in ("amd64", "x86_64"):
        return "x86_64-unknown-linux-gnu"
    fail("no Rust toolchain pinned for {} {}".format(os.name, os.arch))

_vendor = tag_class(attrs = {"manifests": attr.label_list(allow_files = True)})

def _cargo_impl(mctx):
    for triple, repo in _REPOS.items():
        rust_dist(name = repo, triple = triple)
    manifests = []
    for mod in mctx.modules:
        for tag in mod.tags.vendor:
            manifests.extend(tag.manifests)
    cargo_vendor(name = "cargo_vendor", host_toolchain = _REPOS[_host_triple(mctx.os)], manifests = manifests)
    return mctx.extension_metadata(reproducible = False)

# The vendor repo runs the host's cargo, so the result depends on the host OS and arch:
# without these, the lockfile would replay one platform's result on another.
cargo = module_extension(
    implementation = _cargo_impl,
    tag_classes = {"vendor": _vendor},
    os_dependent = True,
    arch_dependent = True,
)
