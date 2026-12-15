import { execFileSync, spawnSync } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { pathToFileURL } from "node:url";
import { afterAll, describe, expect, test } from "vitest";
import {
  auditReleaseNotes,
  classifyCommit,
  extractSection,
  formatReport,
  isInternalPath,
  normalizePublishedNotes,
  parseSection,
  parseSubject,
  runAudit,
} from "./release-notes-audit.mjs";

// Vitest's jsdom environment gives `import.meta.url` a non-file URL, so the
// script is located from the project root that `npm run test` runs in.
const script = path.resolve(process.cwd(), "scripts", "release-notes-audit.mjs");

const changelogWith = (version, body) =>
  `# 变更记录\n\n## [${version}] - 2026-12-09\n\n${body}\n\n## [1.10.0] - 2026-12-01\n\n### Changed\n\n- older\n`;

const commit = (hash, subject, files = [], extra = {}) => ({ hash, subject, body: "", author: "Dev", files, ...extra });

// The audit works on the extracted version section, as runAudit passes it.
const zhWith = (body) => extractSection(changelogWith("1.11.0", body), "1.11.0");
const enWith = (body) => extractSection(changelogWith("1.11.0", body), "1.11.0");

const baseCommits = [
  commit("aaaaaaaa1111111", "feat(auth): device-code sign-in", ["src/types.ts"]),
  commit("bbbbbbbb2222222", "ci: run on pull requests", [".github/workflows/ci.yml"]),
];

function audit(overrides = {}) {
  return auditReleaseNotes({
    version: "1.11.0",
    from: "v1.10.0",
    to: "v1.11.0",
    mergeCount: 1,
    commits: baseCommits,
    zh: zhWith("### Added\n\n- 设备码登录 <!-- aaaaaaa -->\n"),
    en: enWith("### Added\n\n- Device-code sign-in\n"),
    publishedZh: null,
    publishedEn: null,
    ...overrides,
  });
}

describe("parseSubject", () => {
  test("reads type, scope and the breaking marker case-insensitively", () => {
    expect(parseSubject("feat(auth)!: drop the old flow")).toEqual({
      conventional: true,
      type: "feat",
      scope: "auth",
      breaking: true,
    });
    expect(parseSubject("Fix:sync the tray")).toMatchObject({ conventional: true, type: "fix", breaking: false });
  });

  test("treats subjects without a type as non-conventional", () => {
    for (const subject of ["Polish tray popup header layout", "v5: add productization", 'Revert "feat: x"', "1.2.0"]) {
      expect(parseSubject(subject).conventional).toBe(false);
    }
  });
});

describe("classifyCommit", () => {
  test.each(["feat", "fix", "perf"])("flags every %s commit", (type) => {
    expect(classifyCommit({ subject: `${type}(x): change`, files: ["src/x.test.ts"] })).toMatchObject({ kind: "needs-note" });
  });

  test("flags breaking changes of any type and reverts of unknown type", () => {
    expect(classifyCommit({ subject: "chore(api)!: remove endpoint" })).toMatchObject({ kind: "needs-note", reason: "breaking change" });
    expect(classifyCommit({ subject: "chore: tidy", body: "BREAKING CHANGE: config format" })).toMatchObject({
      kind: "needs-note",
      reason: "breaking change",
    });
    expect(classifyCommit({ subject: "revert: undo the tray change" })).toMatchObject({ kind: "needs-note" });
    expect(classifyCommit({ subject: 'Revert "feat: x"' })).toMatchObject({ kind: "needs-note" });
  });

  test("keeps build-only types internal, with a warning when they touch product code", () => {
    for (const type of ["ci", "build", "style", "test"]) {
      expect(classifyCommit({ subject: `${type}: tidy`, files: ["e2e/tauri.e2e.mjs"] })).toMatchObject({
        kind: "internal",
        warn: null,
      });
    }
    expect(
      classifyCommit({ subject: "test(legacy): pin goldens", files: ["src-tauri/src/local_api.rs", "src-tauri/tests/legacy_cli_golden.rs"] }),
    ).toMatchObject({ kind: "internal", warn: expect.stringContaining("touches product code") });
  });

  test("keeps chore, docs and refactor internal only outside product paths", () => {
    expect(classifyCommit({ subject: "chore(deps): pin", files: ["package-lock.json", "src-tauri/Cargo.lock"] })).toMatchObject({ kind: "internal" });
    expect(classifyCommit({ subject: "chore: notes only", files: ["CHANGELOG.md", "CHANGELOG.en.md"] })).toMatchObject({ kind: "internal" });
    expect(classifyCommit({ subject: "docs: refresh screenshots", files: ["assets/screenshots/readme-zh-overview.png", "README.md"] })).toMatchObject({
      kind: "needs-note",
    });
    expect(classifyCommit({ subject: "refactor(tray): reveal actions on hover", files: ["src/components/TrayPopup.tsx"] })).toMatchObject({
      kind: "needs-note",
    });
    expect(classifyCommit({ subject: "docs(refresh): freeze the contract", files: ["docs/refresh-pipeline.md", "fixtures/expected/x.json"] })).toMatchObject({
      kind: "needs-note",
    });
  });

  test("treats the release automation commits as internal", () => {
    for (const subject of [
      "chore(release): prepare v1.11.0",
      "chore(release): finalize v1.9.1",
      "chore(update): publish release notes for 1.11.0",
      "chore(update): publish com.quotabarwin.app 1.11.0",
    ]) {
      expect(classifyCommit({ subject, files: ["README.md", "src-tauri/tauri.conf.json"] })).toMatchObject({ kind: "internal" });
    }
  });

  test("isInternalPath normalizes separators and denies unknown paths", () => {
    expect(isInternalPath("src-tauri\\src\\refresh_pipeline_tests.rs")).toBe(true);
    expect(isInternalPath("./src-tauri/src/refresh_test_support.rs")).toBe(true);
    expect(isInternalPath("src/lib/api.test.ts")).toBe(true);
    expect(isInternalPath("desktop-update.toml")).toBe(false);
    expect(isInternalPath("src-tauri/src/refresh_seams.rs")).toBe(false);
    expect(isInternalPath("examples/remote-providers/registry.json")).toBe(false);
  });
});

describe("extractSection", () => {
  test("returns the heading and body up to the next version heading", () => {
    const changelog = changelogWith("1.11.0", "### Added\n\n- one\n");
    expect(extractSection(changelog, "1.11.0")).toBe("## [1.11.0] - 2026-12-09\n\n### Added\n\n- one");
    expect(extractSection(changelog, "1.10.0")).toBe("## [1.10.0] - 2026-12-01\n\n### Changed\n\n- older");
    expect(extractSection(changelog, "1.1.0")).toBeNull();
    expect(extractSection(changelog, "1.11")).toBeNull();
  });

  test("accepts CRLF changelogs and a version that is the last section", () => {
    expect(extractSection("## [2.0.0] - 2027-01-01\r\n\r\n### Fixed\r\n\r\n- x\r\n", "2.0.0")).toBe(
      "## [2.0.0] - 2027-01-01\n\n### Fixed\n\n- x",
    );
  });
});

describe("parseSection and normalizePublishedNotes", () => {
  test("maps inline comments to bullets and records standalone exclusions with their reason", () => {
    const parsed = parseSection(
      [
        "## [1.11.0] - 2026-12-09",
        "",
        "### Added",
        "",
        "- 登录面板 <!-- 52e8aec -->",
        "- second bullet <!-- 52e8aec e72a2e7 -->",
        "  continued line",
        "",
        "### Changed",
        "",
        "- other",
        "",
        "<!-- no-note 1e92868: WebView2 恢复只在崩溃后生效，用户无感知 -->",
        "<!-- e72a2e7 duplicated as a standalone reference -->",
        "",
      ].join("\n"),
    );
    expect(parsed.version).toBe("1.11.0");
    expect(parsed.date).toBe("2026-12-09");
    expect(parsed.groups.map((group) => [group.title, group.bullets, group.paragraphs])).toEqual([
      ["Added", ["登录面板", "second bullet"], 1],
      ["Changed", ["other"], 0],
    ]);
    expect(parsed.references).toEqual([
      expect.objectContaining({ hash: "52e8aec", mode: "bullet", group: "Added", bulletIndex: 0 }),
      expect.objectContaining({ hash: "52e8aec", mode: "bullet", group: "Added", bulletIndex: 1 }),
      expect.objectContaining({ hash: "e72a2e7", mode: "bullet", group: "Added", bulletIndex: 1 }),
      expect.objectContaining({ hash: "1e92868", mode: "standalone", reason: "WebView2 恢复只在崩溃后生效，用户无感知" }),
      expect.objectContaining({ hash: "e72a2e7", mode: "standalone", reason: "duplicated as a standalone reference" }),
    ]);
  });

  test("does not count comment-only lines as content and strips comments from bullets", () => {
    const parsed = parseSection("## [1.11.0] - 2026-12-09\n\n### Fixed\n\n<!-- no-note abcdef1: CI only -->\n- a <!-- bbbbbbb -->\n<!-- ccccccc -->\n");
    expect(parsed.groups).toEqual([{ title: "Fixed", bullets: ["a"], paragraphs: 0 }]);
    expect(parsed.references.map((reference) => [reference.hash, reference.mode])).toEqual([
      ["abcdef1", "standalone"],
      ["bbbbbbb", "bullet"],
      ["ccccccc", "standalone"],
    ]);
  });

  test("a standalone reference without a reason is reported as such", () => {
    expect(parseSection("<!-- 1e92868 -->").references[0].reason).toBe("");
    expect(parseSection("<!-- skip 1e92868 -->").references[0].reason).toBe("");
    expect(parseSection("<!-- 1e92868: only logs -->").references[0].reason).toBe("only logs");
  });

  test("normalizePublishedNotes removes what the workflow removes", () => {
    const source = "## [1.11.0] - 2026-12-09\n\n### Added\n\n- 设备码登录<!-- aaaaaaa -->\n\n<!-- no-note bbbbbbb: CI only -->\n\n### Changed\n\n- x  \n";
    expect(normalizePublishedNotes(source)).toBe("## [1.11.0] - 2026-12-09\n\n### Added\n\n- 设备码登录\n\n### Changed\n\n- x");
    expect(normalizePublishedNotes(source.replace(/\n/g, "\r\n"))).toBe(normalizePublishedNotes(source));
  });
});

describe("auditReleaseNotes", () => {
  test("passes when every user-visible commit is mapped and the languages line up", () => {
    const result = audit();
    expect(result.ok).toBe(true);
    expect(result.problems).toEqual([]);
    expect(result.rows.map((row) => [row.short, row.kind, row.status])).toEqual([
      ["aaaaaaa", "needs-note", "mapped"],
      ["bbbbbbb", "internal", "internal"],
    ]);
    expect(result.rows[0].notes).toEqual([expect.objectContaining({ file: "CHANGELOG.md", where: "CHANGELOG.md Added #1" })]);
  });

  test("fails on a commit without a decision and names it", () => {
    const result = audit({ zh: zhWith("### Added\n\n- 设备码登录\n") });
    expect(result.ok).toBe(false);
    expect(result.rows[0].status).toBe("unaccounted");
    expect(result.problems).toEqual(["1 commit that could be user-visible has no release-note decision (marked MISSING above)"]);
  });

  test("fails when an exclusion has no reason", () => {
    const result = audit({ zh: zhWith("### Added\n\n- 设备码登录\n\n<!-- no-note aaaaaaa -->\n") });
    expect(result.ok).toBe(false);
    expect(result.rows[0].status).toBe("excluded");
    expect(result.problems[0]).toContain("without a reason");
  });

  test("accepts a justified exclusion and a reference recorded in the English file", () => {
    const excluded = audit({
      commits: [...baseCommits, commit("cccccccc3333333", "fix(webview): recover", ["src-tauri/src/webview_health.rs"])],
      zh: zhWith("### Added\n\n- 设备码登录\n\n<!-- no-note ccccccc: 内部实现，用户无感知 -->\n"),
      en: enWith("### Added\n\n- Device-code sign-in <!-- aaaaaaa -->\n"),
    });
    expect(excluded.ok).toBe(true);
    expect(excluded.rows.map((row) => row.status)).toEqual(["mapped", "internal", "excluded"]);
    expect(excluded.rows[2].exclusion).toEqual({ file: "CHANGELOG.md", reason: "内部实现，用户无感知" });
  });

  test("ignores hashes that match no commit in the range", () => {
    const result = audit({ zh: zhWith("### Added\n\n- 设备码登录 <!-- deadbeef -->\n") });
    expect(result.ok).toBe(false);
    expect(result.rows[0].status).toBe("unaccounted");
  });

  test("fails when a section is missing or the languages drift apart", () => {
    expect(audit({ en: null }).problems).toEqual(["CHANGELOG.en.md has no `## [1.11.0]` section"]);
    expect(audit({ zh: zhWith("### Added\n\n- a <!-- aaaaaaa -->\n- b"), en: enWith("### Added\n\n- a\n\n### Fixed\n\n- c\n") }).problems[0]).toContain(
      "differ in structure",
    );
    expect(
      audit({ en: "## [1.11.0] - 2026-12-08\n\n### Added\n\n- Device-code sign-in\n" }).problems[0],
    ).toContain('heading dates differ');
  });

  test("fails when the published notes no longer match the section, comments aside", () => {
    const published = "## [1.11.0] - 2026-12-09\n\n### Added\n\n- 设备码登录\n\n- 新增一条\n";
    const drifted = audit({ publishedZh: published });
    expect(drifted.ok).toBe(false);
    expect(drifted.problems).toEqual(["updates/notes/1.11.0.md differs from the 1.11.0 section of CHANGELOG.md"]);
    expect(audit({ publishedZh: published, publishedEn: undefined }).published).toEqual({ zh: true, en: false });
    const inSync = audit({
      zh: zhWith("### Added\n\n- 设备码登录<!-- aaaaaaa -->\n\n<!-- no-note bbbbbbb: CI only -->\n"),
      en: enWith("### Added\n\n- Device-code sign-in\r\n"),
      publishedZh: "## [1.11.0] - 2026-12-09\n\n### Added\n\n- 设备码登录\n",
      publishedEn: "## [1.11.0] - 2026-12-09\n\n### Added\n\n- Device-code sign-in\n\n",
    });
    expect(inSync.problems).toEqual([]);
    expect(inSync.ok).toBe(true);
    expect(inSync.published).toEqual({ zh: true, en: true });
  });

  test("fails on a bullet that holds nothing but its reference", () => {
    const result = audit({ zh: zhWith("### Added\n\n- <!-- aaaaaaa -->\n"), en: enWith("### Added\n\n- Device-code sign-in\n") });
    expect(result.rows[0].status).toBe("mapped");
    expect(result.problems).toEqual([
      "CHANGELOG.md has an empty bullet in the 1.11.0 section; a bullet needs text before its `<!-- hash -->`",
    ]);
  });

  test("carries classification warnings for review without failing", () => {
    const result = audit({
      commits: [...baseCommits, commit("dddddddd4444444", "test(legacy): pin goldens", ["src-tauri/src/local_api.rs"])],
    });
    expect(result.ok).toBe(true);
    expect(result.warnings).toEqual([expect.stringContaining("ddddddd")]);
  });

  test("formatReport lists the decisions, the failures and the fix, and ends with the verdict", () => {
    const failing = audit({ zh: zhWith("### Added\n\n- 设备码登录\n\n<!-- no-note aaaaaaa -->\n"), en: null });
    const report = formatReport(failing);
    expect(report).toContain("range: v1.10.0..v1.11.0 (2 commits, 1 merge commits skipped)");
    expect(report).toContain("excluded aaaaaaa  feat(auth): device-code sign-in");
    expect(report).toContain("-> CHANGELOG.md: (no reason)");
    expect(report).toContain("internal bbbbbbb  ci: run on pull requests");
    expect(report).toContain("FAIL  CHANGELOG.en.md has no `## [1.11.0]` section");
    expect(report).toContain("without a reason");
    expect(report).not.toContain("how to account for a MISSING commit:");
    expect(report.trim().endsWith("FAIL")).toBe(true);

    const passing = formatReport(audit());
    expect(passing).toContain("mapped   aaaaaaa  feat(auth): device-code sign-in");
    expect(passing).toContain("-> CHANGELOG.md Added #1");
    expect(passing.trim().endsWith("PASS")).toBe(true);
    expect(passing).not.toContain("rewritten from the CHANGELOG sections");
    expect(formatReport({ ...audit(), written: ["updates/notes/1.11.0.md", "updates/notes/1.11.0.en.md"] })).toContain(
      "rewritten from the CHANGELOG sections",
    );
    expect(formatReport({ ...audit(), written: ["updates/notes/1.11.0.md"] })).toContain(
      "rewritten from the CHANGELOG sections (updates/notes/1.11.0.md only)",
    );
  });
});

describe("runAudit against a real repository", () => {
  const identity = { GIT_AUTHOR_NAME: "Dev", GIT_AUTHOR_EMAIL: "dev@example.com", GIT_COMMITTER_NAME: "Dev", GIT_COMMITTER_EMAIL: "dev@example.com" };
  const bot = { ...identity, GIT_AUTHOR_NAME: "github-actions[bot]", GIT_COMMITTER_NAME: "github-actions[bot]" };
  let repo;
  let hashes = {};
  // Distinct committer dates keep `git log` order deterministic even when the
  // whole repository is created within one second.
  let clock = 0;

  const git = (args, env = identity, cwd = repo) =>
    execFileSync("git", args, { cwd, encoding: "utf8", stdio: ["ignore", "pipe", "pipe"], env: { ...process.env, ...env }, windowsHide: true }).trim();

  const write = (file, content) => {
    mkdirSync(path.dirname(path.join(repo, file)), { recursive: true });
    writeFileSync(path.join(repo, file), content, "utf8");
  };

  const commit = (message, env = identity) => {
    clock += 1;
    const date = `2026-12-01T00:${String(Math.floor(clock / 60)).padStart(2, "0")}:${String(clock % 60).padStart(2, "0")}Z`;
    git(["add", "-A"]);
    git(["-c", "commit.gpgsign=false", "commit", "-q", "-m", message], { ...env, GIT_AUTHOR_DATE: date, GIT_COMMITTER_DATE: date });
    return git(["rev-parse", "HEAD"]);
  };

  // Built after the commits exist so the references carry real hashes.
  const notes = () => ({
    "CHANGELOG.md": [
      "# 变更记录",
      "",
      "## [1.1.0] - 2026-12-09",
      "",
      "### Added",
      "",
      `- 第二个特性 <!-- ${hashes.second} -->`,
      "",
      "### Fixed",
      "",
      `- 分支上的修复 <!-- ${hashes.side} -->`,
      "",
      `<!-- no-note ${hashes.readme}: README wording only -->`,
      "",
      "## [1.0.0] - 2026-12-01",
      "",
      "### Added",
      "",
      "- 第一个特性",
      "",
    ].join("\n"),
    "CHANGELOG.en.md": [
      "# Changelog",
      "",
      "## [1.1.0] - 2026-12-09",
      "",
      "### Added",
      "",
      "- Second feature",
      "",
      "### Fixed",
      "",
      "- Fix from the branch",
      "",
      "## [1.0.0] - 2026-12-01",
      "",
      "### Added",
      "",
      "- First feature",
      "",
    ].join("\n"),
  });
  // What the workflow publishes: the section without its comments.
  const published = "## [1.1.0] - 2026-12-09\n\n### Added\n\n- 第二个特性\n\n### Fixed\n\n- 分支上的修复\n";

  afterAll(() => {
    try {
      rmSync(repo, { recursive: true, force: true });
    } catch {
      // A read-only pack file on Windows is not worth failing the suite over.
    }
  });

  test("audits the tagged version from the previous tag, skipping merges and release automation", () => {
    repo = mkdtempSync(path.join(tmpdir(), "quotabarwin-release-audit-"));
    git(["init", "-q"]);
    write("package.json", '{ "name": "x", "version": "1.0.0" }\n');
    write("src/a.ts", "export const a = 1;\n");
    hashes.first = commit("feat: first feature");
    git(["tag", "-a", "v1.0.0", "-m", "first release"]);
    write("updates/notes/1.0.0.md", "## [1.0.0] - 2026-12-01\n\n### Added\n\n- 第一个特性\n");
    hashes.publish1 = commit("chore(update): publish release notes for 1.0.0", bot);

    write("src/b.ts", "export const b = 2;\n");
    hashes.second = commit("feat(second): add thing");

    git(["checkout", "-q", "-b", "side"]);
    write("src/c.ts", "export const c = 3;\n");
    hashes.side = commit("fix(branch): side fix");
    git(["checkout", "-q", "-"]);
    write("README.md", "# x\n");
    hashes.readme = commit("docs: readme tweak");
    git(["merge", "-q", "--no-ff", "-m", "merge(side): side fix", "side"]);

    write(".github/workflows/ci.yml", "on: [push]\n");
    hashes.ci = commit("ci: run on pull requests");

    write("package.json", '{ "name": "x", "version": "1.1.0" }\n');
    for (const [file, content] of Object.entries(notes())) {
      write(file, content);
    }
    hashes.prepare = commit("chore(release): prepare v1.1.0");
    git(["tag", "v1.1.0"]);
    write("updates/notes/1.1.0.md", published);
    hashes.publish2 = commit("chore(update): publish release notes for 1.1.0", bot);

    const result = runAudit({ repoDir: repo });
    expect(result.problems).toEqual([]);
    expect(result).toMatchObject({ ok: true, version: "1.1.0", from: "v1.0.0", to: "v1.1.0", fromVersion: "1.0.0", mergeCount: 1, commitCount: 6 });
    expect(result.rows.map((row) => [row.hash, row.kind, row.status])).toEqual([
      [hashes.prepare, "internal", "internal"],
      [hashes.ci, "internal", "internal"],
      [hashes.readme, "needs-note", "excluded"],
      [hashes.side, "needs-note", "mapped"],
      [hashes.second, "needs-note", "mapped"],
      [hashes.publish1, "internal", "internal"],
    ]);
    expect(result.rows.find((row) => row.hash === hashes.side).notes).toEqual([
      expect.objectContaining({ file: "CHANGELOG.md", where: "CHANGELOG.md Fixed #1" }),
    ]);
    expect(result.rows.find((row) => row.hash === hashes.readme).exclusion).toEqual({ file: "CHANGELOG.md", reason: "README wording only" });
  }, 60000);

  test("fails while a branch commit is still unmapped", () => {
    write("CHANGELOG.md", notes()["CHANGELOG.md"].replace(`- 分支上的修复 <!-- ${hashes.side} -->\n`, "").replace("### Fixed\n\n", ""));
    write("CHANGELOG.en.md", notes()["CHANGELOG.en.md"].replace("### Fixed\n\n- Fix from the branch\n\n", ""));
    write("updates/notes/1.1.0.md", "## [1.1.0] - 2026-12-09\n\n### Added\n\n- 第二个特性\n");
    const result = runAudit({ repoDir: repo });
    expect(result.rows.find((row) => row.hash === hashes.side).status).toBe("unaccounted");
    expect(result.problems).toEqual(["1 commit that could be user-visible has no release-note decision (marked MISSING above)"]);

    // The command line the workflow and the npm script run.
    const failing = spawnSync(process.execPath, [script, "--repo", repo], { encoding: "utf8" });
    expect(failing.status).toBe(1);
    expect(failing.stdout.trim().endsWith("FAIL")).toBe(true);
    expect(failing.stdout).toContain("MISSING  ");
    expect(failing.stdout).toContain("how to account for a MISSING commit:");
    const asJson = spawnSync(process.execPath, [script, "--repo", repo, "--json"], { encoding: "utf8" });
    expect(asJson.status).toBe(1);
    expect(JSON.parse(asJson.stdout)).toMatchObject({ ok: false, version: "1.1.0", from: "v1.0.0", to: "v1.1.0" });

    // A failing audit never reaches the published notes.
    const before = readFileSync(path.join(repo, "updates/notes/1.1.0.md"), "utf8");
    const refused = spawnSync(process.execPath, [script, "--repo", repo, "--write-published"], { encoding: "utf8" });
    expect(refused.status).toBe(2);
    expect(refused.stderr).toContain("refusing to write the published notes while the audit fails:");
    expect(refused.stderr).toContain("1 commit that could be user-visible has no release-note decision");
    expect(readFileSync(path.join(repo, "updates/notes/1.1.0.md"), "utf8")).toBe(before);
    expect(existsSync(path.join(repo, "updates/notes/1.1.0.en.md"))).toBe(false);
  }, 60000);

  test("audits an unreleased version up to HEAD and compares with the published notes of a released one", () => {
    for (const [file, content] of Object.entries(notes())) {
      write(file, content);
    }
    write("updates/notes/1.1.0.md", published);
    const released = runAudit({ repoDir: repo });
    expect(released.problems).toEqual([]);
    expect(released.ok).toBe(true);

    write("updates/notes/1.1.0.md", "## [1.1.0] - 2026-12-09\n\n### Added\n\n- 第二个特性\n");
    expect(runAudit({ repoDir: repo }).problems).toEqual(["updates/notes/1.1.0.md differs from the 1.1.0 section of CHANGELOG.md"]);

    // A structural failure blocks the rewrite, and nothing is touched.
    write("CHANGELOG.en.md", notes()["CHANGELOG.en.md"].replace("### Fixed\n\n- Fix from the branch\n\n", ""));
    expect(() => runAudit({ repoDir: repo, writePublished: true })).toThrow(
      /refusing to write the published notes while the audit fails:\n  - CHANGELOG\.md and CHANGELOG\.en\.md differ in structure/,
    );
    expect(readFileSync(path.join(repo, "updates/notes/1.1.0.md"), "utf8")).toBe("## [1.1.0] - 2026-12-09\n\n### Added\n\n- 第二个特性\n");
    expect(existsSync(path.join(repo, "updates/notes/1.1.0.en.md"))).toBe(false);
    write("CHANGELOG.en.md", notes()["CHANGELOG.en.md"]);

    // Drift alone is what --write-published repairs: both files are
    // regenerated from the sections, comments stripped, exactly as the
    // release workflow would have written them from the tag.
    const repaired = runAudit({ repoDir: repo, writePublished: true });
    expect(repaired.problems).toEqual([]);
    expect(repaired.written).toEqual(["updates/notes/1.1.0.md", "updates/notes/1.1.0.en.md"]);
    expect(readFileSync(path.join(repo, "updates/notes/1.1.0.md"), "utf8")).toBe(published);
    expect(readFileSync(path.join(repo, "updates/notes/1.1.0.en.md"), "utf8")).toBe(
      "## [1.1.0] - 2026-12-09\n\n### Added\n\n- Second feature\n\n### Fixed\n\n- Fix from the branch\n",
    );

    write("package.json", '{ "name": "x", "version": "1.2.0" }\n');
    write("src/next.ts", "export const next = 1;\n");
    hashes.next = commit("feat: next feature");
    write("CHANGELOG.md", notes()["CHANGELOG.md"].replace("## [1.1.0]", "## [1.2.0] - 2026-12-20\n\n### Added\n\n- 下一个特性\n\n## [1.1.0]"));
    write("CHANGELOG.en.md", notes()["CHANGELOG.en.md"].replace("## [1.1.0]", "## [1.2.0] - 2026-12-20\n\n### Added\n\n- Next feature\n\n## [1.1.0]"));

    const unreleased = runAudit({ repoDir: repo });
    expect(unreleased.problems).toEqual(["1 commit that could be user-visible has no release-note decision (marked MISSING above)"]);
    expect(unreleased).toMatchObject({ ok: false, version: "1.2.0", from: "v1.1.0", to: "HEAD", fromVersion: "1.1.0", commitCount: 2 });
    expect(unreleased.rows.map((row) => [row.hash, row.status])).toEqual([
      [hashes.next, "unaccounted"],
      [hashes.publish2, "internal"],
    ]);
    // An unreleased version has no published notes to write.
    expect(() => runAudit({ repoDir: repo, writePublished: true })).toThrow(
      /refusing to write updates\/notes\/1\.2\.0\.md: v1\.2\.0 is not a tag yet/,
    );
    expect(existsSync(path.join(repo, "updates/notes/1.2.0.md"))).toBe(false);

    write("CHANGELOG.md", readFileSync(path.join(repo, "CHANGELOG.md"), "utf8").replace("- 下一个特性\n", `- 下一个特性 <!-- ${hashes.next} -->\n`));
    const resolved = runAudit({ repoDir: repo });
    expect(resolved.problems).toEqual([]);
    expect(resolved.rows[0].notes).toEqual([expect.objectContaining({ where: "CHANGELOG.md Added #1" })]);
    const passing = spawnSync(process.execPath, [script, "--repo", repo], { encoding: "utf8" });
    expect(passing.status).toBe(0);
    expect(passing.stdout.trim().endsWith("PASS")).toBe(true);
    const rewrite = spawnSync(process.execPath, [script, "--repo", repo, "--version", "1.1.0", "--write-published"], {
      encoding: "utf8",
    });
    expect(rewrite.status).toBe(0);
    expect(rewrite.stdout).toContain("rewritten from the CHANGELOG sections");
    expect(rewrite.stdout.trim().endsWith("PASS")).toBe(true);
  }, 60000);

  test("refuses a shallow clone instead of auditing an incomplete range", () => {
    const shallow = mkdtempSync(path.join(tmpdir(), "quotabarwin-release-audit-shallow-"));
    try {
      execFileSync("git", ["clone", "-q", "--depth", "1", pathToFileURL(repo).href, "."], {
        cwd: shallow,
        stdio: "ignore",
        windowsHide: true,
      });
      expect(() => runAudit({ repoDir: shallow })).toThrow(/shallow clone/);
      const blocked = spawnSync(process.execPath, [script, "--repo", shallow], { encoding: "utf8" });
      expect(blocked.status).toBe(2);
      expect(blocked.stderr.trim()).toBe("release-notes audit cannot run: this is a shallow clone, so the commit range would be incomplete; run `git fetch --unshallow --tags` first (or pass --allow-shallow)");
      expect(blocked.stderr).not.toContain("\n    at ");

      const malformed = spawnSync(process.execPath, [script, "--repo", shallow, "--version", "next"], { encoding: "utf8" });
      expect(malformed.status).toBe(2);
      expect(malformed.stderr.trim()).toBe('release-notes audit cannot run: cannot audit version "next"');
    } finally {
      rmSync(shallow, { recursive: true, force: true });
    }
  }, 60000);
});

describe("command line", () => {
  test("--help prints the usage", () => {
    const run = spawnSync(process.execPath, [script, "--help"], { encoding: "utf8" });
    expect(run.status).toBe(0);
    expect(run.stdout).toContain("Usage: node scripts/release-notes-audit.mjs");
    expect(run.stdout).toContain("[--write-published]");
    expect(run.stdout).toContain("Exit code 2 when the");
  });

  test("a malformed version stops with exit code 2 and one line, not a stack trace", () => {
    const run = spawnSync(process.execPath, [script, "--version", "next"], { encoding: "utf8" });
    expect(run.status).toBe(2);
    expect(run.stderr.trim()).toBe('release-notes audit cannot run: cannot audit version "next"');
  });

  test("an unknown argument is rejected", () => {
    const run = spawnSync(process.execPath, [script, "--force"], { encoding: "utf8" });
    expect(run.status).not.toBe(0);
  });
});
