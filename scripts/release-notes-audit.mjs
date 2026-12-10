#!/usr/bin/env node
import { execFileSync } from "node:child_process";
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

// Audits the release notes of one version against the commits that went into
// it, so that a user-visible change cannot be forgotten simply because it
// landed before the feature the release was prepared around.
//
// The script does not understand commits and never writes a note. It only
// guarantees that every commit which *could* be user-visible has an explicit,
// recorded decision in that version's CHANGELOG section:
//
//   - a bullet that ends with `<!-- <hash> -->` maps the commit to that note;
//   - a standalone `<!-- no-note <hash>: <reason> -->` line says it is not
//     user-visible and why.
//
// Anything else fails. The release workflow strips these comments from the
// published notes (see "Generate release notes" in release.yml).

const scriptDir = path.dirname(fileURLToPath(import.meta.url));
export const defaultRepoRoot = path.resolve(scriptDir, "..");

// ---------------------------------------------------------------------------
// Commit classification
// ---------------------------------------------------------------------------

// Conventional-commit types that change behaviour for users by definition.
export const NOTE_TYPES = new Set(["feat", "fix", "perf"]);
// Types that are internal only while they stay away from product code and docs.
export const SOFT_TYPES = new Set(["chore", "docs", "refactor"]);
// Types that are internal whatever they touch (a warning is raised when they
// touch product code, because the label then deserves a second look).
export const INTERNAL_TYPES = new Set(["ci", "build", "test", "style"]);

// The release workflow's own commits and the version-bump commit.
const RELEASE_AUTOMATION_SUBJECT = /^chore\((release|update)\): (prepare|finalize|publish)\b/;

// Paths that never reach users. Anything not matched here counts as product
// code or user-facing docs (deny by default: an unknown path forces a decision).
const INTERNAL_PATH_PATTERNS = [
  /^\.github\//,
  /^\.vscode\//,
  /^scripts\//,
  /^e2e\//,
  /^fixtures\//,
  /^assets\//,
  /^updates\//,
  /^artifacts\//,
  /^node_modules\//,
  /^src-tauri\/target\//,
  /^src-tauri\/gen\//,
  /^(AGENTS|CLAUDE|CONTRIBUTING|SECURITY|CODE_OF_CONDUCT)\.md$/,
  // A changelog edit is never the user-visible change itself; the commits
  // that changed behaviour are what get accounted for.
  /^CHANGELOG(\.[a-z-]+)?\.md$/,
  /^LICENSE/,
  /^\.git(ignore|attributes|modules)$/,
  /^\.editorconfig$/,
  /^\.npmrc$/,
  /^\.nvmrc$/,
  /^package(-lock)?\.json$/,
  /\.lock$/,
  /^src-tauri\/Cargo\.toml$/,
  /^tsconfig.*\.json$/,
  /^vite\.config\.[cm]?[jt]s$/,
  // Tests and test-only modules.
  /\.(test|spec)\.[cm]?[jt]sx?$/,
  /^src\/test\//,
  /_tests\.rs$/,
  /^src-tauri\/tests\//,
  /^src-tauri\/src\/(refresh_test_support|refresh_live_chain|productization)\.rs$/,
];

export function isInternalPath(file) {
  const normalized = String(file).replace(/\\/g, "/").replace(/^\.?\//, "");
  return INTERNAL_PATH_PATTERNS.some((pattern) => pattern.test(normalized));
}

export function parseSubject(subject) {
  const match = /^([a-zA-Z]+)(?:\(([^)]*)\))?(!)?:\s*(\S.*)$/.exec(String(subject).trim());
  if (!match) {
    return { conventional: false, type: null, scope: null, breaking: false };
  }
  return {
    conventional: true,
    type: match[1].toLowerCase(),
    scope: match[2] ?? null,
    breaking: match[3] === "!",
  };
}

export function classifyCommit({ subject, body = "", files = [] }) {
  if (RELEASE_AUTOMATION_SUBJECT.test(String(subject).trim())) {
    return { kind: "internal", reason: "release automation" };
  }
  const parsed = parseSubject(subject);
  if (!parsed.conventional) {
    return { kind: "needs-note", reason: "subject without a conventional-commit type" };
  }
  const touchesProduct = files.some((file) => !isInternalPath(file));
  const describePaths = touchesProduct ? " touching product code or docs" : " outside product paths";

  if (parsed.breaking || /^BREAKING[- ]CHANGE\b/m.test(body)) {
    return { kind: "needs-note", reason: "breaking change" };
  }
  if (NOTE_TYPES.has(parsed.type)) {
    return { kind: "needs-note", reason: `"${parsed.type}" commit` };
  }
  if (SOFT_TYPES.has(parsed.type)) {
    return touchesProduct
      ? { kind: "needs-note", reason: `"${parsed.type}" commit${describePaths}` }
      : { kind: "internal", reason: `"${parsed.type}"${describePaths}` };
  }
  if (INTERNAL_TYPES.has(parsed.type)) {
    const warn = touchesProduct
      ? `is typed "${parsed.type}" but touches product code or docs; confirm it is not user-visible`
      : null;
    return { kind: "internal", reason: `"${parsed.type}"${describePaths}`, warn };
  }
  return { kind: "needs-note", reason: `"${parsed.type}" commit, which is not a known internal type` };
}

// ---------------------------------------------------------------------------
// CHANGELOG section parsing
// ---------------------------------------------------------------------------

const COMMENT_PATTERN = /<!--(.*?)-->/gs;
const HASH_PATTERN = /(?<![0-9a-zA-Z])[0-9a-f]{7,40}(?![0-9a-zA-Z])/g;
// Words that merely introduce the reason of a standalone reference.
const REASON_PREFIX = /^(?:(?:no-?note|skip(?:ped)?|internal|excluded|not[- ]user[- ]visible)\b)?[\s:：\-–—()]*/i;

function escapeRegExp(text) {
  return String(text).replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

export function parseVersion(version) {
  const core = String(version).trim().split(/[-+]/, 1)[0].split(".");
  const parts = core.map((part) => Number(part));
  return parts.length > 0 && parts.every((part) => Number.isInteger(part) && part >= 0)
    ? parts
    : null;
}

export function compareVersions(left, right) {
  const a = parseVersion(left);
  const b = parseVersion(right);
  if (!a || !b) {
    return null;
  }
  const length = Math.max(a.length, b.length);
  for (let index = 0; index < length; index += 1) {
    const difference = (a[index] ?? 0) - (b[index] ?? 0);
    if (difference !== 0) {
      return Math.sign(difference);
    }
  }
  return 0;
}

// Same boundaries as the workflow's "Generate release notes" step:
// the `## [<version>]` heading up to the next `## [` heading or the end.
export function extractSection(changelog, version) {
  const text = String(changelog).replace(/\r\n/g, "\n");
  const start = new RegExp(`^## \\[${escapeRegExp(version)}\\][^\n]*$`, "m").exec(text);
  if (!start) {
    return null;
  }
  const rest = text.slice(start.index + start[0].length);
  const next = /^## \[/m.exec(rest);
  return (start[0] + (next ? rest.slice(0, next.index) : rest)).trimEnd();
}

export function stripNoteComments(section) {
  return String(section).replace(COMMENT_PATTERN, "");
}

// What the published notes look like: no comments, no trailing spaces, no
// runs of blank lines left behind by a stripped comment. Keep this identical
// to the workflow step that produces artifacts/release-notes*.md.
export function normalizePublishedNotes(text) {
  const lines = stripNoteComments(String(text).replace(/\r\n/g, "\n"))
    .split("\n")
    .map((line) => line.trimEnd());
  return lines.join("\n").replace(/\n{3,}/g, "\n\n").trim();
}

function hashesIn(comment) {
  return (comment.match(HASH_PATTERN) ?? []).map((hash) => hash.toLowerCase());
}

function reasonOf(comment) {
  const withoutHashes = comment.replace(HASH_PATTERN, " ").trim();
  return withoutHashes.replace(REASON_PREFIX, "").trim();
}

export function parseSection(section) {
  const lines = String(section).replace(/\r\n/g, "\n").split("\n");
  const result = {
    version: null,
    date: null,
    groups: [],
    references: [],
  };
  let group = null;
  let paragraph = [];

  const flushParagraph = () => {
    if (paragraph.length > 0) {
      group.paragraphs += 1;
      paragraph = [];
    }
  };

  for (const line of lines) {
    const heading = /^## \[([^\]]+)\]([^\n]*)$/.exec(line);
    if (heading) {
      result.version = heading[1].trim();
      result.date = /\d{4}-\d{2}-\d{2}/.exec(heading[2])?.[0] ?? null;
      continue;
    }
    const subheading = /^#{3,6}\s+(.*)$/.exec(line);
    if (subheading) {
      flushParagraph();
      group = { title: subheading[1].trim(), bullets: [], paragraphs: 0 };
      result.groups.push(group);
      continue;
    }
    if (!line.trim()) {
      flushParagraph();
      continue;
    }

    const comments = line.match(COMMENT_PATTERN) ?? [];
    if (!group) {
      // Content before the first `###` heading belongs to no group; count it
      // as its own unnamed group so zh/en parity still sees it.
      group = { title: "", bullets: [], paragraphs: 0 };
      result.groups.push(group);
    }
    const bullet = /^[-*]\s+(.*)$/.exec(line.trim());
    if (bullet) {
      flushParagraph();
      group.bullets.push(stripNoteComments(bullet[1]).trim());
      for (const raw of comments) {
        const comment = raw.replace(/^<!--|-->$/g, "");
        for (const hash of hashesIn(comment)) {
          result.references.push({
            hash,
            mode: "bullet",
            group: group.title,
            bulletIndex: group.bullets.length - 1,
            reason: null,
          });
        }
      }
      continue;
    }

    // Not a bullet: a comment-only line records an explicit exclusion, any
    // other text is paragraph content.
    const prose = stripNoteComments(line).trim();
    if (prose) {
      paragraph.push(prose);
    }
    for (const raw of comments) {
      const comment = raw.replace(/^<!--|-->$/g, "");
      for (const hash of hashesIn(comment)) {
        result.references.push({
          hash,
          mode: "standalone",
          group: group.title,
          bulletIndex: null,
          reason: reasonOf(comment),
        });
      }
    }
  }
  flushParagraph();
  return result;
}

function describeWhere(reference) {
  const place = reference.group ? `${reference.group} #${reference.bulletIndex + 1}` : `#${reference.bulletIndex + 1}`;
  return `${reference.file} ${place}`;
}

function outlineOf(section) {
  return section.groups.map((group) => `${group.title || "(untitled)"}:${group.bullets.length}/${group.paragraphs}`);
}

// ---------------------------------------------------------------------------
// Audit
// ---------------------------------------------------------------------------

// `commits`: [{ hash, subject, body, author, files }] in the release range.
// `zh` / `en`: the version's CHANGELOG section text, or null when missing.
// `publishedZh` / `publishedEn`: updates/notes/<version>.md[.en.md], or null.
export function auditReleaseNotes({ version, from, to, mergeCount, commits, zh, en, publishedZh, publishedEn }) {
  const problems = [];
  const warnings = [];
  const sections = { zh: zh == null ? null : parseSection(zh), en: en == null ? null : parseSection(en) };
  const files = { zh: "CHANGELOG.md", en: "CHANGELOG.en.md" };

  for (const language of ["zh", "en"]) {
    if (sections[language] == null) {
      problems.push(`${files[language]} has no \`## [${version}]\` section`);
    }
  }
  if (sections.zh && sections.en) {
    if (sections.zh.date !== sections.en.date) {
      problems.push(
        `the ${version} heading dates differ: CHANGELOG.md says "${sections.zh.date}", CHANGELOG.en.md says "${sections.en.date}"`,
      );
    }
    const zhOutline = outlineOf(sections.zh);
    const enOutline = outlineOf(sections.en);
    if (zhOutline.join("|") !== enOutline.join("|")) {
      problems.push(
        `CHANGELOG.md and CHANGELOG.en.md differ in structure for ${version}: zh [${zhOutline.join(", ")}] vs en [${enOutline.join(", ")}]`,
      );
    }
  }
  for (const language of ["zh", "en"]) {
    for (const group of sections[language]?.groups ?? []) {
      if (group.bullets.some((bullet) => !bullet)) {
        problems.push(`${files[language]} has an empty bullet in the ${version} section; a bullet needs text before its \`<!-- hash -->\``);
        break;
      }
    }
  }

  const references = [];
  for (const language of ["zh", "en"]) {
    for (const reference of sections[language]?.references ?? []) {
      references.push({ ...reference, file: files[language] });
    }
  }
  const resolve = (hash) => commits.find((commit) => commit.hash.startsWith(hash)) ?? null;
  const referenceTargetKnown = references.filter((reference) => resolve(reference.hash));

  const rows = commits.map((commit) => {
    const classification = classifyCommit(commit);
    const row = {
      hash: commit.hash,
      short: commit.hash.slice(0, 7),
      subject: commit.subject,
      kind: classification.kind,
      reason: classification.reason,
      warn: classification.warn ?? null,
      status: "internal",
      notes: [],
      exclusion: null,
    };
    if (classification.kind !== "needs-note") {
      return row;
    }
    const own = referenceTargetKnown.filter(
      (reference) => resolve(reference.hash) === commit,
    );
    const mapped = own.filter((reference) => reference.mode === "bullet");
    const excluded = own.filter((reference) => reference.mode === "standalone");
    if (mapped.length > 0) {
      row.status = "mapped";
      row.notes = mapped.map((reference) => ({
        where: describeWhere(reference),
        file: reference.file,
        group: reference.group,
        bulletIndex: reference.bulletIndex,
      }));
    } else if (excluded.length > 0) {
      row.status = "excluded";
      row.exclusion = excluded
        .map((reference) => ({ file: reference.file, reason: reference.reason }))
        .find((entry) => entry.reason) ?? { file: excluded[0].file, reason: "" };
      if (!row.exclusion.reason) {
        problems.push(
          `${row.short} (${commit.subject}) is excluded from the notes without a reason; write \`<!-- no-note ${row.short}: <reason> -->\``,
        );
      }
    } else {
      row.status = "unaccounted";
    }
    return row;
  });

  for (const [language, published] of [["zh", publishedZh], ["en", publishedEn]]) {
    const section = language === "zh" ? zh : en;
    if (published == null || section == null) {
      continue;
    }
    if (normalizePublishedNotes(published) !== normalizePublishedNotes(section)) {
      problems.push(
        `updates/notes/${version}${language === "en" ? ".en" : ""}.md differs from the ${version} section of ${files[language]}`,
      );
    }
  }

  for (const row of rows) {
    if (row.warn) {
      warnings.push(`${row.short} (${row.subject}) ${row.warn}`);
    }
  }

  const unaccounted = rows.filter((row) => row.status === "unaccounted").length;
  if (unaccounted > 0) {
    problems.push(
      `${unaccounted} commit${unaccounted === 1 ? "" : "s"} that could be user-visible ha${unaccounted === 1 ? "s" : "ve"} no release-note decision (marked MISSING above)`,
    );
  }

  return {
    ok: problems.length === 0,
    version,
    from,
    to,
    mergeCount,
    commitCount: commits.length,
    published: { zh: publishedZh != null, en: publishedEn != null },
    rows,
    problems,
    warnings,
  };
}

// ---------------------------------------------------------------------------
// Git plumbing
// ---------------------------------------------------------------------------

function git(repoDir, args) {
  return execFileSync("git", args, {
    cwd: repoDir,
    encoding: "utf8",
    stdio: ["ignore", "pipe", "pipe"],
    windowsHide: true,
    maxBuffer: 64 * 1024 * 1024,
  });
}

function listReleaseTags(repoDir) {
  const out = git(repoDir, ["for-each-ref", "refs/tags", "--format=%(refname:short)%00%(objectname)%00%(*objectname)"]);
  return out
    .split("\n")
    .map((record) => record.trim())
    .filter(Boolean)
    .map((record) => {
      const [name, objectId, peeled] = record.split("\0");
      // Annotated tags peel to the commit; lightweight tags are the commit.
      return { name, commit: peeled || objectId };
    })
    .filter((tag) => /^v\d+(\.\d+)*$/.test(tag.name))
    .map((tag) => ({ ...tag, version: tag.name.slice(1) }));
}

function resolveCommit(repoDir, ref) {
  try {
    return git(repoDir, ["rev-parse", "--verify", "--quiet", `${ref}^{commit}`]).trim();
  } catch {
    return null;
  }
}

export function readCommits(repoDir, from, to) {
  const range = from ? `${from}..${to}` : to;
  const records = git(repoDir, [
    "log",
    range,
    "--no-merges",
    "--format=%x1e%H%x1f%an%x1f%s%x1f%b",
  ]);
  const filesByHash = new Map();
  for (const record of git(repoDir, ["log", range, "--no-merges", "--name-only", "--format=%x1e%H"]).split("\x1e")) {
    const lines = record.split("\n").filter((line) => line.trim());
    if (lines.length === 0) {
      continue;
    }
    filesByHash.set(lines[0].trim(), lines.slice(1).map((line) => line.trim()));
  }
  const commits = records
    .split("\x1e")
    .map((record) => record.replace(/^\n+/, ""))
    .filter(Boolean)
    .map((record) => {
      const [hash, author, subject, body = ""] = record.split("\x1f");
      return {
        hash: hash.trim(),
        author: author.trim(),
        subject: subject.trim(),
        body,
        files: filesByHash.get(hash.trim()) ?? [],
      };
    });
  const mergeCount = Number(git(repoDir, ["rev-list", "--count", "--merges", range]).trim());
  return { commits, mergeCount };
}

export function previousReleaseTag(repoDir, version, toCommit) {
  const ancestors = new Set(git(repoDir, ["rev-list", toCommit]).split("\n").map((line) => line.trim()));
  return listReleaseTags(repoDir)
    .filter((tag) => ancestors.has(tag.commit) && compareVersions(tag.version, version) === -1)
    .sort((a, b) => compareVersions(b.version, a.version))[0] ?? null;
}

const PUBLISHED_NOTES = (version) => ({ zh: `updates/notes/${version}.md`, en: `updates/notes/${version}.en.md` });
const CHANGELOG_FILES = { zh: "CHANGELOG.md", en: "CHANGELOG.en.md" };

// `writePublished` regenerates updates/notes/<version>.md[.en.md] from the
// CHANGELOG sections, for correcting a version that is already released.
export function runAudit({
  repoDir = defaultRepoRoot,
  version,
  from,
  to,
  allowShallow = false,
  writePublished = false,
} = {}) {
  if (git(repoDir, ["rev-parse", "--is-shallow-repository"]).trim() === "true" && !allowShallow) {
    throw new Error(
      "this is a shallow clone, so the commit range would be incomplete; run `git fetch --unshallow --tags` first (or pass --allow-shallow)",
    );
  }
  const packageVersion = JSON.parse(readFileSync(path.join(repoDir, "package.json"), "utf8")).version;
  const targetVersion = version ?? packageVersion;
  if (!/^\d+\.\d+\.\d+$/.test(targetVersion)) {
    throw new Error(`cannot audit version "${targetVersion}"`);
  }
  const tag = `v${targetVersion}`;
  const tagged = resolveCommit(repoDir, tag) !== null;
  const toRef = to ?? (tagged ? tag : "HEAD");
  const toCommit = resolveCommit(repoDir, toRef);
  if (!toCommit) {
    throw new Error(`cannot resolve "${toRef}"`);
  }
  const previous = from ? null : previousReleaseTag(repoDir, targetVersion, toCommit);
  const fromRef = from ?? previous?.name ?? null;
  if (fromRef && !resolveCommit(repoDir, fromRef)) {
    throw new Error(`cannot resolve "${fromRef}"`);
  }
  const { commits, mergeCount } = readCommits(repoDir, fromRef, toRef);

  const read = (file) => (existsSync(path.join(repoDir, file)) ? readFileSync(path.join(repoDir, file), "utf8") : null);
  const changelog = { zh: read(CHANGELOG_FILES.zh), en: read(CHANGELOG_FILES.en) };
  const sections = {
    zh: changelog.zh == null ? null : extractSection(changelog.zh, targetVersion),
    en: changelog.en == null ? null : extractSection(changelog.en, targetVersion),
  };
  const publishedFiles = PUBLISHED_NOTES(targetVersion);
  const audit = () =>
    auditReleaseNotes({
      version: targetVersion,
      from: fromRef,
      to: toRef,
      mergeCount,
      commits,
      zh: sections.zh,
      en: sections.en,
      publishedZh: read(publishedFiles.zh),
      publishedEn: read(publishedFiles.en),
    });

  let result = audit();
  let written = null;
  if (writePublished) {
    // Only a tagged version has published notes: before the tag the release
    // workflow creates them from the tag checkout.
    if (!tagged) {
      throw new Error(
        `refusing to write ${publishedFiles.zh}: v${targetVersion} is not a tag yet, and the release workflow publishes the notes from the tag`,
      );
    }
    const blocking = result.problems.filter((problem) => !problem.startsWith("updates/notes/"));
    if (blocking.length > 0) {
      throw new Error(`refusing to write the published notes while the audit fails:\n  - ${blocking.join("\n  - ")}`);
    }
    written = [];
    for (const language of ["zh", "en"]) {
      if (sections[language] == null) {
        throw new Error(`refusing to write the published notes: ${CHANGELOG_FILES[language]} has no \`## [${targetVersion}]\` section`);
      }
      writeFileSync(path.join(repoDir, publishedFiles[language]), `${normalizePublishedNotes(sections[language])}\n`, "utf8");
      written.push(publishedFiles[language]);
    }
    result = audit();
  }
  return { ...result, repoDir, fromVersion: previous?.version ?? null, written };
}

// ---------------------------------------------------------------------------
// Reporting
// ---------------------------------------------------------------------------

const LABELS = {
  unaccounted: "MISSING  ",
  mapped: "mapped   ",
  excluded: "excluded ",
  internal: "internal ",
};

export function formatReport(result) {
  const lines = [];
  const range = result.from ? `${result.from}..${result.to}` : `history up to ${result.to}`;
  lines.push(`release-notes audit ${result.version}`);
  lines.push(`range: ${range} (${result.commitCount} commits, ${result.mergeCount} merge commits skipped)`);
  lines.push(
    `published notes: updates/notes/${result.version}.md${result.published.en ? " + .en.md" : ""}${result.published.zh ? "" : " (not yet)"}`,
  );
  if (result.written) {
    lines.push(`  rewritten from the CHANGELOG sections${result.written.length === 1 ? ` (${result.written[0]} only)` : ""}`);
  }
  const needed = result.rows.filter((row) => row.kind === "needs-note");
  const missing = needed.filter((row) => row.status === "unaccounted").length;
  lines.push("");
  lines.push(`commits that need a release-note decision (${needed.length})`);
  if (needed.length === 0) {
    lines.push("  (none)");
  }
  for (const row of needed) {
    lines.push(`  ${LABELS[row.status]}${row.short}  ${row.subject}  [${row.reason}]`);
    if (row.status === "mapped") {
      lines.push(`              -> ${row.notes.map((note) => note.where).join(", ")}`);
    } else if (row.status === "excluded") {
      lines.push(`              -> ${row.exclusion.file}: ${row.exclusion.reason || "(no reason)"}`);
    }
  }
  const internal = result.rows.filter((row) => row.kind !== "needs-note");
  lines.push("");
  lines.push(`internal commits (${internal.length})`);
  if (internal.length === 0) {
    lines.push("  (none)");
  }
  for (const row of internal) {
    lines.push(`  ${LABELS.internal}${row.short}  ${row.subject}  [${row.reason}]`);
  }
  if (result.warnings.length > 0) {
    lines.push("");
    lines.push(`warnings (${result.warnings.length})`);
    for (const warning of result.warnings) {
      lines.push(`  WARN  ${warning}`);
    }
  }
  lines.push("");
  if (result.problems.length > 0) {
    lines.push(`problems (${result.problems.length})`);
    for (const problem of result.problems) {
      lines.push(`  FAIL  ${problem}`);
    }
    if (missing > 0) {
      lines.push("");
      lines.push("how to account for a MISSING commit:");
      lines.push(
        `  - user-visible: add a bullet to the [${result.version}] section of CHANGELOG.md that ends with \`<!-- <hash> -->\`,`,
      );
      lines.push("    and mirror the bullet in CHANGELOG.en.md;");
      lines.push(
        "  - not user-visible: add a standalone `<!-- no-note <hash>: <reason> -->` line at the end of the section.",
      );
    }
  }
  lines.push("");
  lines.push(result.ok ? "PASS" : "FAIL");
  return lines.join("\n");
}

function parseArgs(argv) {
  const options = {};
  for (let index = 0; index < argv.length; index += 1) {
    const arg = argv[index];
    const value = () => {
      const next = argv[index + 1];
      if (next == null) {
        throw new Error(`Missing value for ${arg}`);
      }
      index += 1;
      return next;
    };
    if (arg === "--version") options.version = value();
    else if (arg === "--from") options.from = value();
    else if (arg === "--to") options.to = value();
    else if (arg === "--repo") options.repoDir = path.resolve(value());
    else if (arg === "--json") options.json = true;
    else if (arg === "--allow-shallow") options.allowShallow = true;
    else if (arg === "--write-published") options.writePublished = true;
    else if (arg === "--help" || arg === "-h") options.help = true;
    else throw new Error(`Unknown argument: ${arg}`);
  }
  return options;
}

const HELP = `Usage: node scripts/release-notes-audit.mjs [--version x.y.z] [--from <ref>] [--to <ref>] [--repo <dir>] [--json] [--write-published]

Audits the release notes of one version against every commit since the
previous release tag. Without --version the package.json version is used;
without --to the tag v<version> when it exists, otherwise HEAD; without
--from the greatest release tag below <version>.

--write-published regenerates updates/notes/<version>.md and .en.md from the
CHANGELOG sections, the same way the release workflow does, for correcting a
version that is already released. It refuses an unreleased version, and it
refuses to write while the audit fails.

Exit code 1 when a commit that could be user-visible has no recorded
decision in the version's CHANGELOG section, when CHANGELOG.md and
CHANGELOG.en.md differ in structure, or when updates/notes/<version>.md
no longer matches the section it was published from. Exit code 2 when the
audit cannot run at all (shallow clone, unknown ref, malformed version).`;

function main() {
  const options = parseArgs(process.argv.slice(2));
  if (options.help) {
    process.stdout.write(`${HELP}\n`);
    return;
  }
  let result;
  try {
    result = runAudit(options);
  } catch (error) {
    process.stderr.write(`release-notes audit cannot run: ${error.message}\n`);
    process.exitCode = 2;
    return;
  }
  if (options.json) {
    process.stdout.write(`${JSON.stringify(result, null, 2)}\n`);
  } else {
    process.stdout.write(`${formatReport(result)}\n`);
  }
  process.exitCode = result.ok ? 0 : 1;
}

if (process.argv[1] && fileURLToPath(import.meta.url) === path.resolve(process.argv[1])) {
  main();
}
