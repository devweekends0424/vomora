#!/usr/bin/env python3
"""Offline check of simple Markdown links against exactly cased Git paths."""
import argparse
from collections import Counter
from pathlib import Path, PurePosixPath
import posixpath
import re
import subprocess
import unicodedata
from urllib.parse import unquote, urlsplit

DEFAULT_DOCS = ("README.md", "README.en.md", "HELP.md", "docs/FEATURE-REQUIREMENTS.md", "THIRD_PARTY_NOTICES.md")
FIRST_RUN_LABELS = ("Choose VRM", "Local AI", "List models (no generation)", "Voice test")
# For these labels only, require a literal English operand of an existing
# tr("JA", "EN")-shaped call, not a bare occurrence of the English string.
EN_TR = re.compile(r'\btr\(\s*"(?:[^"\\]|\\.)*"\s*,\s*"([^"\\]*)"\s*\)')
LINK = re.compile(r"(?<![\\!])\[[^\]\n]*\]\(([#A-Za-z0-9_%./-][^\s()]*)\)")
HEADING = re.compile(r"^ {0,3}#{1,6}\s+(.+?)\s*#*\s*$")
FENCE = re.compile(r"^ {0,3}(`{3,}|~{3,})(.*)$")


def markdown_lines(content):
    """Skip fenced examples; this is intentionally not a general MD parser."""
    fence = None
    for number, line in enumerate(content.splitlines(), 1):
        match = FENCE.match(line)
        if fence:
            if match and match[1][0] == fence[0] and len(match[1]) >= len(fence) and not match[2].strip():
                fence = None
        elif match:
            fence = match[1]
        else:
            yield number, line


def heading_ids(content):
    used = set()
    duplicates = Counter()
    for _, line in markdown_lines(content):
        match = HEADING.match(line)
        if not match:
            continue
        plain = LINK.sub(lambda link: link[0].split("](", 1)[0][1:], match[1])
        slug = "".join(
            char if char != " " else "-"
            for char in plain.lower() if char in " -_" or unicodedata.category(char)[0] in "LMN"
        )
        name = slug
        while name in used:
            duplicates[slug] += 1
            name = f"{slug}-{duplicates[slug]}"
        used.add(name)
    return used


def tracked_paths(root):
    result = subprocess.run(
        ["git", "-C", str(root), "ls-files", "-z"], capture_output=True,
        check=True, timeout=10,
    )
    return {name.decode("utf-8") for name in result.stdout.split(b"\0") if name}


def check(root, docs, tracked):
    issues = []
    folded = {name.casefold() for name in tracked}
    anchors = {}
    for doc in docs:
        if doc not in tracked:
            issues.append((doc, 0, "source-not-tracked"))
            continue
        for line_no, line in markdown_lines((root / doc).read_text(encoding="utf-8")):
            # Ignore inline code examples; README links use simple one-line syntax.
            line = re.sub(r"`[^`]*`", "", line)
            for match in LINK.finditer(line):
                url = urlsplit(match[1])
                if url.scheme or url.netloc:
                    continue
                path = unquote(url.path)
                if path.startswith("/"):
                    continue  # Not a repository-relative path.
                target = posixpath.normpath(posixpath.join(posixpath.dirname(doc), path)) if path else doc
                if target not in tracked:
                    reason = "path-case-mismatch" if target.casefold() in folded else "not-tracked"
                    issues.append((doc, line_no, reason))
                elif url.fragment and PurePosixPath(target).suffix == ".md":
                    if target not in anchors:
                        anchors[target] = heading_ids((root / target).read_text(encoding="utf-8"))
                    if unquote(url.fragment) not in anchors[target]:
                        issues.append((doc, line_no, "fragment-not-found"))
    return issues



def missing_settings_labels(expected, *rust_snippets):
    found = {label for source in rust_snippets for label in EN_TR.findall(source)
             if label}
    return tuple(label for label in expected if label not in found)


def check_first_run_labels(root):
    english = (root / "HELP.md").read_text(encoding="utf-8").split("## English", 1)[1]
    paths = ("src/main.rs", "src/studio_controls.rs")
    sources = (root.joinpath(path).read_text(encoding="utf-8") for path in paths)
    missing = missing_settings_labels(FIRST_RUN_LABELS, *sources)
    absent = tuple(label for label in FIRST_RUN_LABELS if f"**{label}**" not in english)
    return tuple(dict.fromkeys(missing + absent))

def release_doc_checks(root, tracked):
    from verify_source_release import validate_application_license

    for name in ("LICENSE-MIT", "LICENSE-APACHE", "THIRD_PARTY_NOTICES.md"):
        if name not in tracked or not (root / name).read_text(encoding="utf-8").strip():
            raise ValueError("missing tracked licensing document")
    validate_application_license((root / "Cargo.toml").read_text(encoding="utf-8"))
    return check(root, (*DEFAULT_DOCS, "PUBLIC_RELEASE_CHECKLIST.md", "docs/RELEASE-NOTES.md"), tracked)


def issue_summary(issues, limit=12):
    visible = issues if limit is None else issues[:limit]
    lines = [f"{doc}:{line}: {reason}" for doc, line, reason in visible]
    if issues:
        lines.append(f"ISSUES: total={len(issues)}, shown={len(visible)}, omitted={len(issues)-len(visible)}")
    return lines


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("docs", nargs="*", default=DEFAULT_DOCS, help="tracked repo-relative markdown paths")
    parser.add_argument("--release-docs", action="store_true", help="also check release links and license metadata")
    parser.add_argument("--all-issues", action="store_true", help="print all local findings instead of the bounded preview")
    args = parser.parse_args()
    root = Path(__file__).resolve().parents[1]
    try:
        tracked = tracked_paths(root)
        issues = check(root, args.docs, tracked)
        if args.release_docs:
            issues.extend(release_doc_checks(root, tracked))
        if "HELP.md" in args.docs:
            issues.extend(("HELP.md", 0, f"english-setting-label-mismatch: {label}")
                          for label in check_first_run_labels(root))
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        print(f"ERROR: {type(error).__name__}")
        return 2
    for line in issue_summary(issues, None if args.all_issues else 12):
        print(line)
    if not issues:
        print(f"OK: {len(args.docs)} documents")
        if args.release_docs:
            print("Release document links and license metadata checked; no runtime or publication checks.")
    return bool(issues)


if __name__ == "__main__":
    raise SystemExit(main())
