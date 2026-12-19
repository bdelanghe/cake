"cargo_test: one `cargo test` of cake's workspace as a Bazel test, hermetic, so Buildbarn can run it"

load("@rules_shell//shell:sh_test.bzl", "sh_test")

def cargo_test(name, args, size = "enormous", tags = [], **kwargs):
    sh_test(
        name = name,
        size = size,
        srcs = ["//tools/cargo:cargo_test.sh"],
        args = [
            "$(rootpath //tools/cargo:toolchain_root)",
            "$(rootpath @cargo_vendor//:ROOT)",
        ] + args,
        data = [
            "//:workspace_srcs",
            "//tools/cargo:toolchain",
            "//tools/cargo:toolchain_root",
            "@cargo_vendor//:files",
            "@cargo_vendor//:ROOT",
        ],
        tags = tags,
        **kwargs
    )
