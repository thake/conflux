#!/usr/bin/env python3
"""Static architectural boundary guard for Conflux (<0.2 s).

Enforces the protocol-isolation, GStreamer-free core, and portable-icon rules
codified in `AGENTS.md` without waiting for a full Cargo rebuild:
  1. Zero protocol crate imports in `conflux-ui/src/` outside `registry.rs` & `test_harness/`.
  2. Zero `protocol_id() == / !=` behavioral branches in `conflux-ui/src/` & `conflux-cli/src/`.
  3. Zero protocol crate imports in `conflux-cli/src/` outside `lib.rs`, `probe.rs`, `join.rs`.
  4. Zero `conflux-sfb-media` in `conflux-ui/Cargo.toml` `[dependencies]`, and all 6 protocol
     crates remain optional behind `protocol-*` features.
  5. Pure crates (`conflux-common`, `conflux-rtc`, `conflux-core`, and the 6 protocol crates)
     keep zero non-optional dependencies on `gstreamer`, `gtk4`, `wgpu`, `ironrdp`,
     `conflux-media`, `conflux-effects`, or `conflux-sfb-media`; `conflux-core` has zero
     protocol dependencies even in `[dev-dependencies]`; `ironrdp` is restricted exclusively
     to `conflux-sfb-media`.
  6. Zero raw `.icon_name(` calls in `conflux-ui/src/` production code outside `icons.rs`.
"""

from pathlib import Path
import re
import sys
import tomllib

PROTOCOL_CRATES = (
    "conflux-sfb",
    "conflux-bbb",
    "conflux-livekit",
    "conflux-cms",
    "conflux-jitsi",
    "conflux-matrix",
)
PROTOCOL_IDENT_RE = re.compile(
    r"\b(conflux_(?:sfb|bbb|livekit|cms|jitsi|matrix|sfb_media))\b"
)
PROTO_BRANCH_RE = re.compile(r"protocol_id\s*\(\s*\)\s*(?:==|!=)")
RAW_ICON_NAME_RE = re.compile(r"\.icon_name\s*\(")

HEAVY_MEDIA_UI_DEPS = {
    "gstreamer",
    "gstreamer-app",
    "gstreamer-base",
    "gstreamer-video",
    "gtk4",
    "wgpu",
    "ironrdp",
    "ironrdp-server",
    "conflux-media",
    "conflux-effects",
    "conflux-sfb-media",
}

PURE_CRATES = (
    "conflux-common",
    "conflux-rtc",
    "conflux-core",
    *PROTOCOL_CRATES,
)


def strip_non_test_code_lines(path: Path) -> list[tuple[int, str]]:
    """Returns `(line_no, code_without_line_comment)` excluding `#[cfg(test)]` blocks."""
    out: list[tuple[int, str]] = []
    in_test = False
    for idx, raw in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
        stripped = raw.strip()
        if stripped.startswith("#[cfg(test)]"):
            in_test = True
        if in_test or stripped.startswith("//"):
            continue
        code = raw.split("//", 1)[0]
        if code.strip():
            out.append((idx, code))
    return out


def is_optional_dep(spec: object) -> bool:
    return isinstance(spec, dict) and bool(spec.get("optional", False))


def check_ui_sources(repo: Path, violations: list[str]) -> int:
    ui_src = repo / "crates" / "conflux-ui" / "src"
    checked = 0
    for rs in sorted(ui_src.rglob("*.rs")):
        rel = rs.relative_to(repo).as_posix()
        if "/test_harness/" in rel:
            continue
        checked += 1
        lines = strip_non_test_code_lines(rs)
        is_registry = rel.endswith("crates/conflux-ui/src/registry.rs")
        is_icons = rel.endswith("crates/conflux-ui/src/icons.rs")
        for ln, code in lines:
            if not is_registry:
                m = PROTOCOL_IDENT_RE.search(code)
                if m:
                    violations.append(
                        f"  {rel}:{ln}: forbidden protocol crate reference `{m.group(1)}` outside registry.rs"
                    )
            if PROTO_BRANCH_RE.search(code):
                violations.append(
                    f"  {rel}:{ln}: forbidden `protocol_id()` behavioral branch in conflux-ui"
                )
            if not is_icons and RAW_ICON_NAME_RE.search(code):
                violations.append(
                    f"  {rel}:{ln}: raw `.icon_name(...)` outside icons.rs (use portable icon helpers)"
                )
    return checked


def check_cli_sources(repo: Path, violations: list[str]) -> int:
    cli_src = repo / "crates" / "conflux-cli" / "src"
    checked = 0
    allowed_sfb = {
        "crates/conflux-cli/src/lib.rs",
        "crates/conflux-cli/src/probe.rs",
        "crates/conflux-cli/src/join.rs",
    }
    for rs in sorted(cli_src.rglob("*.rs")):
        rel = rs.relative_to(repo).as_posix()
        checked += 1
        for ln, code in strip_non_test_code_lines(rs):
            if rel not in allowed_sfb:
                m = PROTOCOL_IDENT_RE.search(code)
                if m:
                    violations.append(
                        f"  {rel}:{ln}: forbidden protocol crate reference `{m.group(1)}` in protocol-blind CLI module"
                    )
            if PROTO_BRANCH_RE.search(code):
                violations.append(
                    f"  {rel}:{ln}: forbidden `protocol_id()` behavioral branch in conflux-cli"
                )
    return checked


def check_manifests(repo: Path, violations: list[str]) -> int:
    checked = 0
    crates_dir = repo / "crates"

    # 1. Check conflux-ui Cargo.toml
    ui_toml = crates_dir / "conflux-ui" / "Cargo.toml"
    ui_data = tomllib.loads(ui_toml.read_text(encoding="utf-8"))
    ui_deps = ui_data.get("dependencies", {})
    checked += 1
    if "conflux-sfb-media" in ui_deps:
        violations.append(
            "  crates/conflux-ui/Cargo.toml: `conflux-sfb-media` must not be in [dependencies]"
        )
    for proto in PROTOCOL_CRATES:
        if proto in ui_deps and not is_optional_dep(ui_deps[proto]):
            violations.append(
                f"  crates/conflux-ui/Cargo.toml: `{proto}` must be optional (`optional = true`)"
            )

    # 2. Check pure crates (no non-optional GStreamer/GTK/wgpu/ironrdp; conflux-core zero protocol deps)
    for crate in PURE_CRATES:
        toml_path = crates_dir / crate / "Cargo.toml"
        data = tomllib.loads(toml_path.read_text(encoding="utf-8"))
        deps = data.get("dependencies", {})
        dev_deps = data.get("dev-dependencies", {})
        checked += 1
        for dep_name, spec in deps.items():
            if dep_name in HEAVY_MEDIA_UI_DEPS and not is_optional_dep(spec):
                violations.append(
                    f"  crates/{crate}/Cargo.toml: default dependency `{dep_name}` forbidden in pure crate"
                )
        for dep_name in dev_deps:
            if dep_name in HEAVY_MEDIA_UI_DEPS:
                violations.append(
                    f"  crates/{crate}/Cargo.toml: dev-dependency `{dep_name}` forbidden in pure crate"
                )
        if crate == "conflux-core":
            for section_name, section in (("dependencies", deps), ("dev-dependencies", dev_deps)):
                for proto in PROTOCOL_CRATES:
                    if proto in section:
                        violations.append(
                            f"  crates/conflux-core/Cargo.toml: `{proto}` forbidden in [{section_name}]"
                        )

    # 3. Ensure `ironrdp*` is exclusively owned by `conflux-sfb-media`
    for toml_path in sorted(crates_dir.glob("*/Cargo.toml")):
        crate_name = toml_path.parent.name
        if crate_name == "conflux-sfb-media":
            continue
        data = tomllib.loads(toml_path.read_text(encoding="utf-8"))
        for section_name in ("dependencies", "dev-dependencies"):
            for dep_name in data.get(section_name, {}):
                if dep_name.startswith("ironrdp"):
                    violations.append(
                        f"  crates/{crate_name}/Cargo.toml: `{dep_name}` is allowed only in conflux-sfb-media"
                    )

    return checked


def main() -> int:
    repo = Path(__file__).resolve().parent.parent
    violations: list[str] = []
    ui_count = check_ui_sources(repo, violations)
    cli_count = check_cli_sources(repo, violations)
    manifest_count = check_manifests(repo, violations)

    if violations:
        print("ARCHITECTURAL BOUNDARY CHECK FAILED:", file=sys.stderr)
        for v in violations:
            print(v, file=sys.stderr)
        return 1

    print(
        f"BOUNDARY_CHECK_OK ({ui_count} UI files, {cli_count} CLI files, "
        f"{manifest_count} manifests verified)"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
