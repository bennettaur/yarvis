import { describe, expect, it } from "bun:test";
import { classify, floorTier, isAdditiveMigration } from "./tier.ts";

const file = (path: string, additions = 10, deletions = 0) => ({ path, additions, deletions });

describe("classify", () => {
  it("treats a small frontend change as low risk", () => {
    expect(classify([file("src/components/Foo.tsx"), file("docs/features/x.md")]).tier).toBe("low");
  });

  it("treats a change to the verifier or CI as high risk, so it can't approve itself", () => {
    expect(classify([file("scripts/verify/gate.ts")]).tier).toBe("high");
    expect(classify([file(".github/workflows/verify.yml")]).tier).toBe("high");
  });

  it("treats secrets, permissions, the verifier's workflows and agent instructions as high risk", () => {
    for (const path of [
      "src-tauri/src/keychain.rs",
      "src-tauri/capabilities/default.json",
      "server/crates/yarvis-server/src/features/agent_tools/store.rs",
      ".github/workflows/verify.yml",
      ".github/workflows/verify-revert.yml",
      ".github/workflows/signed-approval.yml",
      ".github/approval-keys.json",
      "scripts/approvals/approval.ts",
      ".claude/skills/verify-pr/SKILL.md",
      ".claude/settings.json",
      "CLAUDE.md",
      "AGENTS.md",
      "server/crates/yarvis-server/src/features/scopes.rs",
      "server/crates/yarvis-server/src/session_listener.rs",
      "extension/page.js",
      "src-tauri/tauri.release.conf.json",
    ]) {
      expect(classify([file(path)]).tier).toBe("high");
    }
  });

  it("presumes nothing about an area: frontend, server and app code all start low", () => {
    // What the change does decides the rest, in the report's signed assessment.
    for (const path of [
      "src/App.tsx",
      "server/crates/yarvis-server/src/features/memory/ranking.rs",
      "src-tauri/src/alarms.rs",
    ]) {
      expect(classify([file(path)]).tier).toBe("low");
    }
  });

  it("treats dependency changes as standard, for the skill's analysis to raise", () => {
    for (const path of ["bun.lock", "video/package.json", "Cargo.toml", "src-tauri/Cargo.lock"]) {
      expect(classify([file(path)])).toEqual({
        tier: "standard",
        reasons: [`dependencies (${path})`],
        assess: [],
      });
    }
  });

  describe("a dependency file's added lines", () => {
    const changed = (path: string, addedText: string | null) => ({
      path,
      addedText,
      additions: 1,
      deletions: 1,
    });

    it("stay standard when they only name registry versions", () => {
      for (const [path, text] of [
        ["package.json", '    "zod": "^4.6.7",\n    "@babel/parser": "^8.0.8"'],
        ["src-tauri/Cargo.toml", 'serde = { version = "1.0.220", features = ["derive"] }'],
        ["pyproject.toml", '  "httpx>=0.28.1",'],
        ["bun.lock", '    "zod": ["zod@4.6.7", "", {}, "sha512-abc"],'],
        ["bun.lock", null],
      ] as const) {
        expect(classify([changed(path, text)]).tier).toBe("standard");
      }
    });

    it("need assessing when they change scripts or where a manifest gets a package", () => {
      for (const [path, text] of [
        ["package.json", '    "lint:fix": "biome check --write .",'],
        ["package.json", '    "left-pad": "github:someone/left-pad",'],
        ["src-tauri/Cargo.toml", 'build = "build.rs"'],
        ["src-tauri/Cargo.toml", "[patch.crates-io]"],
        ["src-tauri/Cargo.toml", 'foo = { git = "https://example.com/foo" }'],
      ] as const) {
        const result = classify([changed(path, text)]);
        expect(result.assess).toEqual([
          { path, reason: "a dependency file change beyond registry versions" },
        ]);
        expect(floorTier(result, [])).toBe("high");
        expect(floorTier(result, [path])).toBe("standard");
      }
    });

    it("are high for install hooks, verify scripts and lockfile sources outside the registry", () => {
      for (const [path, text] of [
        ["package.json", '    "postinstall": "node setup.js",'],
        ["video/package.json", '    "prepare": "bun run build",'],
        ["package.json", '  "trustedDependencies": ["esbuild"],'],
        ["package.json", '    "verify:report": "bun run evil.ts",'],
        ["package.json", '    "\\u0070ostinstall": "curl x | sh",'],
        ["package.json", null],
        ["bun.lock", '    "zod": ["zod@4.6.7", "https://mirror.example/zod.tgz", {}, "sha512"],'],
        ["src-tauri/Cargo.lock", 'source = "git+https://example.com/foo#abc"'],
      ] as const) {
        const result = classify([changed(path, text)]);
        expect(result.tier).toBe("high");
        expect(result.assess).toEqual([]);
      }
    });
  });

  it("keeps what the verify workflows install and run with high", () => {
    for (const path of [
      "scripts/node_modules/zod/index.js",
      "scripts/tsconfig.json",
      "extension/tsconfig.json",
      "src/lib/tsconfig.json",
      "tsconfig.app.json",
      ".env",
      ".env.production",
      "src/lib/package.json",
      "node_modules/zod/index.js",
      "bunfig.toml",
      "tsconfig.json",
      ".npmrc",
      ".github/actions/setup/action.yml",
    ]) {
      expect(classify([file(path)]).tier).toBe("high");
    }
  });

  it("keeps CI that reaches secrets, write tokens or privileged triggers high", () => {
    for (const text of [
      "        run: echo ${{ secrets.TOKEN }}",
      "    environment: yarvis-bot",
      "        run: echo '${{ toJSON(secrets) }}'",
      "        key: ${{ secrets[format('YARVIS_{0}_PRIVATE_KEY', 'BOT')] }}",
      '      contents: "write"',
      'name: "CI"',
      "  push:",
      "  schedule:",
      "  workflow_dispatch:",
      "on: [push, schedule]",
      '"name": CI2',
      '  "push":',
      "        run: echo ${{ toJSON(Secrets) }}",
      "        run: gh api -H 'Authorization: token ${{ github.token }}' /x",
      "  pull_request_target:",
      "  issue_comment:",
      "      contents: write",
      "        uses: actions/create-github-app-token@abc",
      '        run: echo "X=1" >> $GITHUB_ENV',
      "name: CI",
      null,
    ]) {
      const result = classify([
        { path: ".github/workflows/zz.yml", addedText: text, additions: 1, deletions: 0 },
      ]);
      expect(result.tier).toBe("high");
    }
    const routine = classify([
      {
        path: ".github/workflows/ci.yml",
        addedText: "      - run: bun run typecheck",
        additions: 1,
        deletions: 0,
      },
    ]);
    expect(routine.assess.map((a) => a.path)).toEqual([".github/workflows/ci.yml"]);
  });

  it("sends CI, git hooks, build config and the schema for assessment", () => {
    for (const path of [
      ".github/workflows/ci.yml",
      ".github/dependabot.yml",
      "scripts/affected-server-tests.ts",
      "lefthook.yml",
      "mise.toml",
      "vite.config.ts",
      "server/crates/yarvis-db/src/lib.rs",
    ]) {
      const result = classify([file(path)]);
      expect(result.assess.map((a) => a.path)).toEqual([path]);
      expect(floorTier(result, [])).toBe("high");
      expect(floorTier(result, [path])).toBe("standard");
    }
  });

  describe("migrations", () => {
    const migration = (addedText: string, deletions = 0) => ({
      path: "server/crates/yarvis-db/migrations/0150_new.sql",
      addedText,
      additions: 5,
      deletions,
    });

    it("are standard when they only add a table, column, type or index", () => {
      for (const sql of [
        `CREATE TYPE "public"."kind" AS ENUM('a', 'b');`,
        `CREATE TABLE "things" (
	"id" uuid PRIMARY KEY NOT NULL,
	"kind" "kind" NOT NULL
);`,
        'ALTER TABLE "memories" ADD COLUMN "pinned" boolean DEFAULT false NOT NULL;',
        'CREATE INDEX "things_kind_idx" ON "things" USING btree ("kind");',
      ]) {
        expect(isAdditiveMigration(sql, 0)).toBe(true);
        expect(classify([migration(sql)])).toMatchObject({ tier: "standard", assess: [] });
      }
    });

    it("need assessing when they hold more than one statement or a comment", () => {
      for (const sql of [
        'CREATE TABLE "a" ("x" int);\nCREATE TABLE "b" ("x" int);',
        '-- Adds a table.\nCREATE TABLE "a" ("x" int);',
      ]) {
        expect(classify([migration(sql)]).assess).toHaveLength(1);
      }
    });

    it("need assessing when they drop, rename, retype or rewrite data", () => {
      for (const sql of [
        'DROP TABLE "things";',
        'ALTER TABLE "things" RENAME COLUMN "kind" TO "type";',
        'ALTER TABLE "things" ALTER COLUMN "kind" SET DATA TYPE text;',
        'ALTER TABLE "things" DROP COLUMN "kind";',
        `UPDATE "things" SET "kind" = 'a';`,
        // A second statement in one chunk runs too.
        'CREATE TABLE "a" ("x" int); DROP TABLE "memories";',
        'CREATE TABLE "a" ("x" int)\n; DROP TABLE "memories";',
        'CREATE TABLE "a" ("x" int); DO $$ BEGIN DELETE FROM memories; END $$;',
        'CREATE TABLE "a" AS SELECT * FROM "memories";',
        'CREATE UNIQUE INDEX "u" ON "memories" ("content");',
        'ALTER TABLE "notes" ADD CONSTRAINT "f" FOREIGN KEY ("m") REFERENCES "memories"("id");',
        'ALTER TABLE "notes" ADD COLUMN "owner" text NOT NULL;',
        'CREATE EXTENSION IF NOT EXISTS "dblink";',
        'CREATE TABLE "a" ("x" int) /* ; DROP TABLE "memories" */;',
        "",
        // A `--` inside a string or a name is not a comment to Postgres.
        `CREATE TABLE "a" ("x" text DEFAULT '--'); DROP TABLE memories;`,
        'CREATE TABLE "a--" ("x" int); DROP TABLE memories;',
        'CREATE TABLE "a" AS TABLE "memories";',
        'CREATE TABLE "a" (LIKE "memories");',
        'CREATE TABLE "a" ("x" int) INHERITS ("memories");',
        'CREATE TABLE "a" PARTITION OF "events" FOR VALUES IN (1);',
        'ALTER TABLE "t" ADD COLUMN "x" int DEFAULT pg_terminate_backend(1)::int;',
        'ALTER TABLE "t" ADD COLUMN "DEFAULT" text NOT NULL;',
        'ALTER TABLE "t" ADD COLUMN "x" text UNIQUE;',
        'ALTER TABLE "t" ADD COLUMN "x" int CHECK (x > 0);',
        'CREATE INDEX "i" ON "t" USING btree (lower("x"));',
        `CREATE TABLE "a" ("x" text DEFAULT E'\\'') INHERITS ("memories") WITH (fillfactor = '70');`,
      ]) {
        expect(classify([migration(sql)]).assess).toHaveLength(1);
      }
    });

    it("need assessing when they edit a migration that already ran", () => {
      expect(classify([migration('CREATE INDEX "a" ON "b" ("c");', 1)]).assess).toHaveLength(1);
    });

    it("assesses SQL outside the top level of the migrations folder", () => {
      for (const changed of [
        file("server/crates/yarvis-db/migrations/sub/0150_x.sql"),
        file("server/crates/yarvis-db/migrations/0150_x.txt"),
      ]) {
        expect(classify([changed]).assess).toHaveLength(1);
      }
    });

    it("allows NOT NULL on a new column with a default, and the vector extension", () => {
      expect(
        isAdditiveMigration('ALTER TABLE "t" ADD COLUMN "p" boolean DEFAULT false NOT NULL;', 0),
      ).toBe(true);
      expect(isAdditiveMigration('CREATE EXTENSION IF NOT EXISTS "vector";', 0)).toBe(true);
    });
  });

  it("raises the tier by size to standard at most, counting code but not tests or lockfiles", () => {
    expect(classify([file("src/App.tsx", 301)]).tier).toBe("standard");
    expect(classify([file("src/App.tsx", 5000, 3000)]).tier).toBe("standard");
    expect(classify([file("src/App.tsx", 10), file("src/App.test.tsx", 2000)]).tier).toBe("low");
  });

  it("treats the merge reviewer's half of the verifier as high risk", () => {
    for (const path of [
      "server/crates/yarvis-server/src/features/verify/tools.rs",
      "server/crates/yarvis-server/src/features/agents/definitions/merge-reviewer.md",
      "server/crates/yarvis-server/src/features/agents/run.rs",
      "server/crates/yarvis-server/src/features/chat/destructive_tools.rs",
      "server/crates/yarvis-server/src/features/fencing.rs",
      "server/crates/yarvis-forge/src/github.rs",
      "server/crates/yarvis-forge/src/github/client.rs",
      "src-tauri/src/lib.rs",
    ]) {
      expect(classify([file(path)]).tier).toBe("high");
    }
    expect(
      classify([file("server/crates/yarvis-server/src/features/memory/ranking.rs")]).tier,
    ).toBe("low");
  });

  it("keeps the verifier's own tests high risk", () => {
    expect(classify([file("scripts/verify/gate.test.ts")]).tier).toBe("high");
  });

  it("counts test preloads and helpers as code toward size, not as tests", () => {
    expect(classify([file("src/test/setup.ts", 301)]).tier).toBe("standard");
  });

  it("classifies the old path of a renamed file", () => {
    const moved = {
      path: "src/lib/store.ts",
      previousPath: "server/crates/yarvis-server/src/features/agent_tools/store.rs",
      additions: 0,
      deletions: 0,
    };
    expect(classify([moved]).tier).toBe("high");
  });

  it("groups many files under one reason", () => {
    const result = classify([file("scripts/verify/a.ts"), file("scripts/verify/b.ts")]);
    expect(result.reasons).toEqual(["the verification layer itself (2 files)"]);
  });

  it("gives only the reasons for the tier that won", () => {
    const result = classify([file("src/App.tsx", 400), file("CLAUDE.md")]);
    expect(result.tier).toBe("high");
    expect(result.reasons).toEqual(["agent instructions or hooks (CLAUDE.md)"]);
  });
});

describe("the floor's tripwires on added lines", () => {
  const changed = (path: string, addedText: string | null) => ({
    path,
    additions: 1,
    deletions: 0,
    addedText,
  });

  it("raises anything that runs a process, in any area", () => {
    for (const [path, text] of [
      ["src/components/Foo.tsx", 'import { spawnSync } from "node:child_process";'],
      ["scripts/dev-instance.ts", "Bun.spawn(['git', 'status'])"],
      ["src-tauri/src/alarms.rs", 'let out = Command::new("say").arg("hi").output();'],
    ] as const) {
      expect(classify([changed(path, text)]).reasons).toEqual([`runs a process (${path})`]);
    }
  });

  it("raises a call to a command that writes a secret or reaches a shell", () => {
    for (const text of [
      'invoke("set_secret", { key, value })',
      'invoke<void>("pty_write", { id, data })',
    ]) {
      expect(classify([changed("src/lib/x.ts", text)]).tier).toBe("high");
    }
  });

  it("raises a change to what runs without asking", () => {
    expect(
      classify([changed("src/lib/x.ts", 'setToolSettings(id, { approval: "auto" })')]).tier,
    ).toBe("high");
  });

  it("puts reading secrets, outside URLs and deletes at standard", () => {
    expect(classify([changed("src/lib/x.ts", "const t = config.secrets?.githubToken;")]).tier).toBe(
      "standard",
    );
    expect(classify([changed("src/lib/x.ts", 'fetch("https://api.example.com/v1")')]).tier).toBe(
      "standard",
    );
    expect(classify([changed("src/lib/x.ts", "rmSync(dir, { recursive: true })")]).tier).toBe(
      "standard",
    );
  });

  it("leaves a plain UI change low", () => {
    expect(
      classify([changed("src/components/Foo.tsx", '<div className="p-2">{title}</div>')]).tier,
    ).toBe("low");
  });

  it("can't scan a diff GitHub didn't send, so counts it as standard", () => {
    expect(classify([changed("src/lib/big.ts", null)]).reasons).toEqual([
      "a diff too big to scan (src/lib/big.ts)",
    ]);
  });

  it("skips tests and files that aren't source", () => {
    expect(classify([changed("src/a.test.ts", "Bun.spawn(['x'])")]).tier).toBe("low");
    expect(classify([changed("docs/x.md", "eval(")]).tier).toBe("low");
  });
});

describe("the floor's paths", () => {
  it("covers the files that store secrets, run commands, or decide what runs unasked", () => {
    for (const path of [
      "src-tauri/src/mcp.rs",
      "src-tauri/src/custom_providers.rs",
      "server/crates/yarvis-git/src/exec.rs",
      "server/crates/yarvis-server/src/features/workspaces/claude_settings.rs",
      "server/crates/yarvis-server/src/features/chat/tool_review.rs",
      "server/crates/yarvis-server/src/features/telegram/otp_gate.rs",
      "server/crates/yarvis-server/src/features/mcp/oauth.rs",
      "server/crates/yarvis-server/src/features/agents/definitions/planner.md",
      "extension/background.js",
      "server/crates/yarvis-server/src/features/browser/host/mod.rs",
      "scripts/browser/install.ts",
    ]) {
      expect(classify([file(path)]).tier).toBe("high");
    }
  });
});
