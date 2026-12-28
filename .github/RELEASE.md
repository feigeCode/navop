# Navop Release Operations

## Normal release

`CHANGELOG.md` is the single source of truth for user-facing release notes. Generate the bilingual entry before creating a release tag:

```bash
python3 script/changelog.py upsert \
  --tag v0.10.1 \
  --date 2026-08-01 \
  --notes-file /private/tmp/navop-v0.10.1-release-notes.md \
  --changelog CHANGELOG.md

python3 script/changelog.py extract \
  --tag v0.10.1 \
  --changelog CHANGELOG.md \
  --output /private/tmp/navop-v0.10.1-release-notes-from-changelog.md

git diff -- CHANGELOG.md
```

Review the extracted Markdown and make sure it matches the source notes, including both the Chinese `更新内容` / `修复与优化` and English `What's New` / `Fixes and Improvements` content sections and the CNB mirror download line. Commit the changelog entry before creating or pushing the tag.

The normal release sequence is:

1. Generate, review, and commit the target version entry in `CHANGELOG.md`.
2. Bump the application version **in all four manifests at once** (`crates/navop_app/Cargo.toml`, `apps/navop/Cargo.toml`, `apps/navop-shell/Cargo.toml`, `apps/navop-data/Cargo.toml`, plus `Cargo.lock`) to the target `X.Y.Z` **inside the same `dev` → `main` release pull request**. `main` is a protected branch (PR + `CI gate`, `enforce_admins=true`), so the version change cannot be pushed to `main` directly.
3. Merge the release pull request once CI passes; `main` now carries both the changelog entry and the bumped version.
4. On `main`, run `script/release-tag.sh vX.Y.Z`. The script refuses to proceed unless all four manifests already equal the tag and the bilingual changelog entry is present; it then creates and pushes the `v*` tag (tag pushes are not branch-protected).
5. `Release Trigger` dispatches the shared `Release` workflow on the `main` branch.
6. The workflow checks the unified application version (all four manifests) and the tagged changelog entry before starting expensive builds.
7. The full `navop` product builds its six platforms (macOS ARM64/x86_64, Linux x86_64/ARM64, Windows x86_64/x86); `navop-shell` and `navop-data` additionally build their four primary platforms (macOS ARM64/x86_64, Linux x86_64, Windows x64) — all in one matrix. The `products` input (`all` / `full` / `standalone`) trims the matrix when repairing a release.
8. After all requested platforms finish, the workflow extracts the tagged entry, uses it as the GitHub Release body, and writes the same Markdown to every R2 manifest's `release_notes` field (up to six manifests per channel run: one per product).
9. Once every uploaded object has been verified, the other `releases/<tag>/` prefixes are pruned. R2 keeps the tag that was just uploaded plus the tags that `updates/latest.json` and `updates/beta/latest.json` point at: a stable upload has already moved the stable manifest to itself, so in practice the bucket keeps the new stable tag and the current beta, while a beta upload keeps the new beta and the current stable. Nothing becomes unreachable — every `updates/**/latest.json` points at a retained tag, and older installers stay on their GitHub Release and on the CNB mirror.

The build workflow checks out the requested tag, while the workflow itself runs from `main`. This keeps Cargo input caches and sccache data reusable across tags and repair runs.

## Standalone MCP npm release

The standalone MCP server npm packages (`@navop/mcp-server`, including the JS launcher and platform packages) and their npm release workflow live in the separate [navop-mcp](https://github.com/feigeCode/navop-mcp) repository. Tag and version inputs for npm releases are handled there; the main `release.yml` in this repository does not build or upload `navop-server` artifacts.

## Release-only pull requests

A pull request that only carries the `CHANGELOG.md` entry and the version bump does not need the platform matrix. `.github/workflows/ci.yml` classifies every pull request in the `classify` job through `script/release_pr.py check`:

- The pull request qualifies only when every changed file is `CHANGELOG.md`, `Cargo.lock`, or one of the four version manifests (`crates/navop_app/Cargo.toml`, `apps/navop/Cargo.toml`, `apps/navop-shell/Cargo.toml`, `apps/navop-data/Cargo.toml`), and the `Cargo.toml` / `Cargo.lock` diff contains nothing but `version = "..."` lines. Any other file, or a dependency change in any manifest, keeps the full matrix.
- When it qualifies, the per-platform `build` jobs are skipped and the release metadata is validated instead: all four manifests must carry the same version as the `navop_app` package in `Cargo.lock`, and the bilingual entry for that version must exist, be complete (`更新内容` / `修复与优化` plus `What's New` / `Fixes and Improvements`) and carry the CNB mirror line.
- Each CI `build` job is one runner that normally runs that platform's tests, the three products' build-shape checks, the opt-in `embedded-webview` check (Linux) and the Windows RDP probe after `push` to `main` — the same "one runner per platform, products looped inside the runner" layout as `release.yml`.
- `CI gate` stays the only required status check, and it still fails the pull request when the classification itself fails, so an invalid release entry cannot reach `main`.
- If the diff cannot be computed (for example a fork pull request whose head commit was not fetched), the classifier falls back to the full matrix.

A release pull request keeps the fast path after `main` is merged back into `dev`, because the classifier only looks at the diff against the base branch.

## Branch model

- `dev` is the development branch. Changes are pushed and validated here before a release; **no release tag may be created on `dev`**.
- `main` is the release branch and is protected: changes land via pull request, and CI must pass before merging. All release tags — stable and beta — must be created on `main`.
- Cut a release by merging the validated work from `dev` into `main` — including the five-manifest version bump (`crates/navop_app/Cargo.toml` + `apps/*/Cargo.toml`) and `Cargo.lock` — then creating the `v*` tag on `main` with `script/release-tag.sh` (or `script/beta-release.sh` for beta). The version bump must ride the pull request because direct pushes to `main` are rejected (GH006); only the tag is pushed directly.

## Unified product releases（统一 tag 三产品发布）

一个 tag 同时发布三个产品：全量 `navop`、独立 `navop-shell`、独立 `navop-data`。三个 app crate 的 `[package].version` 必须与 `navop_app` 完全一致（`env!("CARGO_PKG_VERSION")` 编译进各自二进制，feed 比较依赖它）。

- **矩阵**：`release.yml` 的 `Resolve platform matrix` 步骤按平台生成 6 个条目，每个条目只启动一个 runner；`products` 是空格分隔的 cargo 包名列表，四个主平台为 `navop navop-shell navop-data`，linux-arm64 / win32 仅 `navop`。runner 内按产品依次调用 Cargo，共享 target、sccache 和相同编译单元，但不合并三个产品的 features；各产品保持独立依赖裁剪，之后按产品循环打包。全量与独立打包步骤分别由精确的 `has_full` / `has_standalone` 布尔矩阵字段控制。
- **`products` 输入**：`all`（默认）= 全量 + 两独立产品；`full` = 仅全量；`standalone` = 仅独立产品（选 linux-arm64/windows-x86 平台时会显式报错，因为独立产品不覆盖这两个平台）。
- **产物命名**：公开安装包统一 `{product}-{version}-{public_label}`（如 `navop-shell-0.23.0-macos-arm64.dmg`、`navop-data-0.23.0-windows-x64.msi`）；自更新器直连的 updater 资产为 `{binary}-{target}.tar.gz|.zip`。独立产品不做 deb/rpm/AppImage/GPU stack。
- **更新清单（6 份 = 3 产品 × 2 通道）**：全量 `updates/latest.json`（stable）/ `updates/beta/latest.json`（beta）；navop-shell `updates/navop-shell/shell/[beta/]latest.json`；navop-data `updates/navop-data/data/[beta/]latest.json`。键位与 `crates/app_kit/src/update/config.rs` 的 `feed_url()` 推导一致，schema 相同、共用同一份 release_notes。
- **自更新安装**：`install.rs` 按运行时 identity（`crate::identity()`）参数化 bundle/exe/binary 候选名，独立产品可自更新；全量保留 `OnetCli.app` / `onetcli.exe` legacy 兼容。

## Beta 发布通道

beta 通道把测试版与稳定版的更新清单彻底分开：稳定通道继续读写 `updates/latest.json`（老客户端唯一认识的地址），beta 只写 `updates/beta/latest.json`。beta tag 仍然是完整的 GitHub Release，只是会被显式标记为 prerelease。

> 首次使用前的前置条件：`release-trigger.yml` 用 `--ref main` 取 workflow 定义，所以 channel/prerelease 的改动必须已合入 `main`。否则跑的是 main 上的旧版 `release.yml`——不带 `--prerelease`、也不传 `channel`。

### 版本线约定

- beta 的 base 永远是**下一个稳定版**：`0.23.0-beta.1 → 0.23.0`。beta 稳定后就地转正，版本号去掉 `-beta.N`。
- 不要给已发布的稳定版开补丁 beta 线（例如 `0.22.1-beta`）：那会让老客户端把测试版当成同一版本线的修复更新。
- 同一 base 的 beta 依次递增：`0.23.0-beta.1`、`0.23.0-beta.2`……每个 beta 都是独立 tag、独立 Release、独立安装包前缀 `releases/<tag>/`。

### 发布流程（tag 只能在 main 上）

beta 与稳定版共用同一套 `dev` → `main` 发布 PR 流程，**禁止在 `dev` 或其它分支上创建发布 tag**：

1. 在 `dev` 上准备发布 PR：把 5 个 manifest（`crates/navop_app/Cargo.toml`、`apps/navop/Cargo.toml`、`apps/navop-shell/Cargo.toml`、`apps/navop-data/Cargo.toml`、`apps/navop-server/Cargo.toml`）的版本统一改成 `X.Y.Z-beta.N`（`X.Y.Z` 是下一个稳定版），同步 `Cargo.lock`，并写入 `CHANGELOG.md` 双语条目（中文 `更新内容` / `修复与优化` + 英文 `What's New` / `Fixes and Improvements` + CNB 镜像行）。
2. 走 `dev` → `main` 发布 PR，等 `CI gate` 通过后合并。`main` 受保护，版本变更不能直接 push。
3. 在 `main` 上（工作区干净、已同步 `origin/main`）运行：

   ```bash
   script/beta-release.sh
   ```

   脚本只接受已合入 `main` 的 `X.Y.Z-beta.N` 统一版本，校验后委托 `script/release-tag.sh vX.Y.Z-beta.N` 创建并推送 tag；`--dry-run` 只打印将要发布的 tag。也可以直接运行 `script/release-tag.sh vX.Y.Z-beta.N`。脚本不会修改版本、写 CHANGELOG，也不会提交或推送 `dev`。
4. tag 推送触发 `Release Trigger`；它会先校验该 tag 能从 `main` 到达，再派发 `Release`。`release.yml` 的 `prepare` 与 `upload-r2.yml` 会重复同样的校验，不在 `main` 历史中的 tag 直接报错退出，不会构建或写更新清单。

### 发一个 beta 会发生什么

1. `git push origin <tag>` 触发 `Release Trigger`；校验 tag 位于 `main` 历史后派发 `Release`。
2. `Release` 取 `main` 分支上的 workflow 定义运行；`prepare` job 再次校验 tag 位于 `main` 上，并按 tag 推导出 `channel=beta`。
3. 构建完成后创建/更新 GitHub Release，并追加 `--prerelease`。必须如此：否则 GitHub 的 `/releases/latest` 会把 beta 当成最新稳定版推给所有老客户端。
4. 派发 `upload-r2.yml` 时显式带 `-f channel=beta`：安装包照常上传到 `releases/<tag>/`，更新清单写到 `updates/beta/latest.json`。
5. 稳定清单 `updates/latest.json` 完全不动，所有走稳定通道的现有用户不受影响。

### 转正（promotion）

beta 验证稳定后，按正常发布流程把 `dev` 合进 `main`：在 release PR 里把四个 manifest 的版本从 `X.Y.Z-beta.N` 统一改成 `X.Y.Z`，整理 `CHANGELOG.md` 中该版本的条目，合并后在 `main` 上执行 `script/release-tag.sh vX.Y.Z`。这条稳定 tag 会把同一版本写回 `updates/latest.json` 与两个独立产品清单，beta 清单留在原地作为历史。

### 回滚

- beta 发布失败（tag 打错、changelog 缺条目）：删除 tag（`git tag -d vX.Y.Z-beta.N`、`git push origin :refs/tags/vX.Y.Z-beta.N`），修正后通过新的 `dev` → `main` 发布 PR 合入再打 tag。beta 不影响稳定清单，通常无须额外回滚。
- 万一稳定清单被污染（例如误用 beta tag 跑了 stable 通道）：用一个已知正确的稳定 tag 重跑 `upload-r2.yml`（`-f tag=vX.Y.Z -f channel=stable`），脚本会幂等重建 `updates/latest.json` 与 `releases/<tag>/` 下的安装包。
- `node script/test-release-packaging.mjs` 里有一组回归断言（含假 aws 仿真），保证 beta tag 永远只写 `updates/beta/latest.json`。

## Update feed assets and the CNB mirror（feed 资产与 CNB 镜像）

Every run of `upload-r2.yml` also copies the channel manifests onto the GitHub Release under flat `feed-*.json` asset names: `feed-navop.json` / `feed-navop-shell.json` / `feed-navop-data.json` on the stable channel and `feed-navop-beta.json` / `feed-navop-shell-beta.json` / `feed-navop-data-beta.json` on beta. This is not a second feed format — it exists because the CNB mirror (`https://cnb.cool/navop-dev/navop`) only synchronizes **GitHub Release assets**, and repository file raw URLs are not anonymously readable there. The Release assets are therefore the only place the CNB side can serve a manifest from a plain GET.

- **稳定发布同时刷新 beta 清单**：a stable run also publishes the exact same stable manifests as `feed-<product>-beta.json` and overwrites the R2 beta keys (`updates/beta/latest.json`, `updates/navop-shell/shell/beta/latest.json`, `updates/navop-data/data/beta/latest.json`) with that same stable manifest. Beta clients only read the beta feed/assets; without this refresh they would stay pinned to the last beta forever and never receive a new stable release. A beta run still writes only the beta keys and beta asset names, so the stable feed and the un-suffixed asset names are never touched.
- **CNB 同步由 `upload-r2.yml` 最后派发**：`sync-cnb-release-assets.yml` must run after the `feed-*.json` assets exist. The dispatch used to live at the end of `release.yml`, which raced the concurrent `upload-r2.yml` run and could complete before the feed assets were uploaded. `release.yml` now dispatches only `upload-r2.yml` (with `-f channel`), and the CNB sync is dispatched by the last step of `upload-r2.yml`.
- **`feed-*.json` 不会被误当成安装包**：the installer download/upload globs are `navop-*` / `navop_*`, and the manifest's `packages` list keeps only names matching `/^navop[-_]/`, so feed assets never appear in `downloads`, `fallback_downloads` or `packages`, and never land under the R2 `releases/<tag>/` prefix.
- **CNB 只保留最新 5 个版本**：CNB 对象存储免费额度 100 GiB，统计「制品、LFS 对象、图片及附件」，而单版镜像（三个产品 × 多平台 × 多种包格式）已涨到约 3 GiB，历史 Release 会持续吃额度直到按 ¥1/GiB/月 计费。因此 `sync-cnb-release-assets.yml` 在每同步完一个 tag 后会调用 `.github/scripts/prune-cnb-releases.sh`，只保留版本号最大的 5 个 Release，并额外保底保留最新稳定版与最新 beta 各一个（两条通道的客户端都按「最新 tag」取 `feed-*.json`，保底保证任何情况下都拿得到清单）。清理**只删 CNB Release，不动 git tag** —— 更新器靠 git refs 广告发现新版本，tag 没了就永远收不到更新。脚本拒绝在「本次同步的 tag 不在 CNB 上」时清理，避免镜像没传成功反而把旧版本删光；令牌缺 `repo-release:rw` 时任务报错并提示更新 `CNB_TOKEN`。

## Changelog format

The newest entry belongs immediately after the `<!-- NAVOP_RELEASES -->` marker:

```markdown
## [v0.10.1] - 2026-08-01

#### 更新内容

- ...

#### 修复与优化

- ...

国内下载：如果 GitHub 下载较慢，可从 [CNB 镜像](https://cnb.cool/navop-dev/navop/-/releases/tag/v0.10.1) 下载桌面端安装包

---

#### What's New

- ...

#### Fixes and Improvements

- ...

**Full Changelog**: https://github.com/feigeCode/navop/compare/v0.10.0...v0.10.1
```

Do not edit generated GitHub or R2 release notes independently for a normal release. Update `CHANGELOG.md`, create a new tag when appropriate, and let the workflows extract the entry. The extraction tool demotes the entry's headings by one level; entries no longer carry the `## 中文` / `## English` language headings, and every new entry must include the CNB mirror download line so the GitHub Release body and R2 `release_notes` show it automatically.

## Repair one platform

Do not move the release tag. Open **Actions → Release → Run workflow**, enter the existing tag, and select only the failed platform:

| Selection | Target |
| --- | --- |
| `macos-arm64` | `aarch64-apple-darwin` |
| `macos-x64` | `x86_64-apple-darwin` |
| `linux-x64` | `x86_64-unknown-linux-gnu` |
| `linux-arm64` | `aarch64-unknown-linux-gnu` |
| `windows-x64` | `x86_64-pc-windows-msvc` |

The repair run rebuilds only the selected platform, overwrites its assets on the existing GitHub Release, regenerates the complete `sha256sums.txt`, synchronizes the GitHub Release body from the changelog stored in that tag, and triggers R2 synchronization. Assets from other platforms are preserved. The `products` input works the same way for product selection: `all` rebuilds the full product plus both standalone products on the selected platform, `full`/`standalone` trim the matrix to one side. Selecting `standalone` together with `linux-arm64` or `windows-x86` fails fast — standalone products do not cover those platforms.

Tags created before `CHANGELOG.md` was introduced are treated as legacy repairs: if the GitHub Release already exists, its current body is preserved and reused for R2. A new Release cannot be created from a tag that has neither a tracked changelog entry nor an existing legacy Release body.

For a failed matrix job in the same workflow run, prefer **Re-run failed jobs**. Successful platform jobs and their workflow artifacts remain available to the final publish job.

## Cache model

- CI, Release, and ARM Linux use the same Cargo registry and Git dependency cache namespace, keyed only by runner OS and `Cargo.lock`. Linux x86_64 can therefore seed Linux ARM64 inputs, and macOS ARM64 can seed macOS x86_64 inputs.
- Rust compilation uses sccache with the GitHub Actions backend in every Rust build workflow. All five release platforms run from the same default `main` workflow scope and reuse compiler objects from earlier runs for the same target and profile.
- The implicit `Swatinem/rust-cache` inside `actions-rust-lang/setup-rust-toolchain` is disabled, and `target/` is not stored by `actions/cache`. This avoids duplicating multi-gigabyte target archives that would evict useful sccache objects from GitHub's repository cache quota.
- Release jobs explicitly start sccache and keep it alive through long linking and LTO phases so the final statistics cover the complete build.
- Build caches are shared through workflow runs on the default `main` branch instead of being isolated under each release tag.
- ARM Linux uses two Cargo build jobs, thin LTO, and 16 codegen units to reduce peak memory while retaining release optimization.

## Safety properties

- Release operations are serialized per tag and are never auto-cancelled.
- A single-platform repair requires the GitHub Release to already exist.
- A new release tag must contain a valid bilingual `CHANGELOG.md` entry before builds begin.
- GitHub Release notes and R2 updater `release_notes` are extracted from the same tagged changelog entry.
- Publishing uses `--clobber` only for newly built platform files and `sha256sums.txt`.
- R2 keeps the tag that was just uploaded plus whatever the two channel manifests (`updates/latest.json` and `updates/beta/latest.json`) point at, so stable and beta-channel downloads both keep working. Beta releases prune too: one beta is about 2.2 GB spread over three products and six targets, and leaving every beta behind exhausted the 10 GB free tier. The prune step runs after the upload has been verified object by object and never carries `always()`, so a failed upload leaves the existing objects alone; it refuses to delete anything when its own tag is missing from R2. If `updates/latest.json` cannot be read the step skips pruning entirely (never delete the last stable installers), and if the beta manifest is unreadable it falls back to keeping the highest beta tag. Objects under `updates/` are never deleted.
- Legacy pre-changelog repairs preserve their existing GitHub Release body.
- All five primary platform builds belong to one matrix, so they start in parallel and a failed job can be rerun without rebuilding successful matrix jobs.
