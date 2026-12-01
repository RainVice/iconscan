# iconscan (`ics`)

> 轻量、零运行时依赖的本地项目图片与图标相似度搜索 CLI（纯 Rust 实现），面向 **AI Agent** 与 **终端开发者**。  
> 无需打开 IDE、无需启动常驻服务，一条命令即可在多模块项目中快速找出相同或视觉高度相似的本地图片资源，避免重复引入素材。

---

## 核心特性

- **极简轻量单文件**：100% 纯 Rust 实现，零 C/C++ 原生依赖，Windows Release 单文件仅 **~3.4 MB**，启动几乎瞬时。
- **全格式安全解码**：
  - **PNG / WebP / JPG / JPEG**：按文件内容魔数自动识别真实编码（兼容扩展名与实际编码不一致的文件，如 PNG 内容保存为 `.webp`）。
  - **SVG**：内置安全文本预检（拦截 `<script>`、`<!DOCTYPE>`、`<!ENTITY>`、`<foreignObject>` 与外部 `http(s)/ftp/file/jar` 引用，保留标准 `xmlns="http://www.w3.org/2000/svg"`），通过 `resvg` 无外部访问光栅化。
  - **Android VectorDrawable XML**：2KB 头部快速闸门只放行 `<vector>` 根元素（自动跳过 `<selector>` / `<shape>` / `<layer-list>` / `<animated-vector>` 等），支持 `#AARRGGBB`/`#ARGB`、主题色引用（`@color/...` / `?attr/...`）白化兜底、`<group>` 变换合成、`<clip-path>` 兄弟作用域、`<aapt:attr>` 线性/径向渐变与根级 `android:tint`。
- **两阶段高精度匹配引擎**：
  - **粗筛（64px）**：裁透明边距 + 预乘空间双三次缩放居中，提取浅/深背景 pHash（二维 Type-II DCT）与预乘 RGBA 四通道梯度 pHash + 双向 dHash，并行位运算筛选。
  - **精排（128px）**：五尺度积分图 MS-SSIM（视觉亮度 + 内部结构梯度）+ 双向 3/4 Chamfer 边缘距离 + Alpha Dice，按计算成本由低到高阈值短路，能准确区分“同圆底不同内图案”与纯透明边距差异。
- **自动项目资源目录探测**：开箱识别 **HarmonyOS / Android / Compose Multiplatform / KMP / 前端 `src/assets` / 常规 `resources`/`assets`/`public`/`static`**，自动排除隐藏目录、测试 source set 与构建/依赖目录；也支持 `--dir` 直接扫指定目录。
- **零污染临时磁盘缓存**：默认缓存在系统临时目录（Windows `%TEMP%\ics-cache`），按项目根 SHA-256 隔离、GZIP 压缩原子写入，删除 CLI 不会在系统用户目录残留垃圾。
- **AI Agent 友好**：默认 `stdout` 仅输出纯净单行 JSON（不传图片与 Base64），所有错误与诊断走 `stderr`，提供清晰退出码与配套 [`SKILL.md`](skill/image-similarity-search/SKILL.md)。

---

## 快速开始

### 1. 一键安装（推荐，无需 Rust 环境）

脚本会自动从 [GitHub Releases](https://github.com/RainVice/iconscan/releases) 下载对应平台的预编译单文件、校验 `SHA256SUMS.txt` 并配置好命令路径（**无需管理员权限**，重跑即可升级）：

**Windows (x86_64, PowerShell)**：

```powershell
# 安装 / 升级（默认装到 %LOCALAPPDATA%\ics\bin\ics.exe 并加入用户 PATH）
irm https://raw.githubusercontent.com/RainVice/iconscan/main/install.ps1 | iex

# 卸载（自动清理安装目录、用户 PATH 与临时缓存）
$env:ICS_UNINSTALL="1"; irm https://raw.githubusercontent.com/RainVice/iconscan/main/install.ps1 | iex
```

**macOS (Apple Silicon) / Linux (x86_64)**：

```bash
# 安装 / 升级（默认装到 ~/.local/bin/ics）
curl -fsSL https://raw.githubusercontent.com/RainVice/iconscan/main/install.sh | sh

# 卸载（自动清理二进制、数据目录与临时缓存）
curl -fsSL https://raw.githubusercontent.com/RainVice/iconscan/main/install.sh | sh -s -- --uninstall
```

> 可选环境变量：
> - `ICS_VERSION=v0.1.0`：安装指定版本（默认拉取最新 Release）。
> - `ICS_DOWNLOAD_BASE=<镜像前缀>`：替换 Release 下载地址前缀（例如国内镜像加速）。
> - Windows 也可直接从 Releases 页手动下载 `ics-v*-windows-x86_64.zip`，解压 `ics.exe` 到任意 `PATH` 目录即可使用。

### 2. 从源码构建（可选）

如果希望自行编译，需要 Rust 工具链（Edition 2024）。本项目全部使用纯 Rust 依赖，**Windows 下无需安装 Visual Studio C++ Build Tools 或 MSYS2**，直接使用 `x86_64-pc-windows-gnu` 工具链即可编译：

```powershell
# Windows 若尚未安装 Rust，可用精简 GNU 工具链（免 MSVC）
rustup-init.exe -y --default-host x86_64-pc-windows-gnu --profile minimal
```

克隆并构建（或直接 `cargo install --git https://github.com/RainVice/iconscan.git`）：

```bash
git clone https://github.com/RainVice/iconscan.git
cd iconscan
cargo test
cargo build --release
```

编译产物位于 `target/release/ics.exe`（macOS / Linux 为 `target/release/ics`）。

### 3. 一条命令查重

```bash
# 在项目根目录自动探测资源目录并查重单张图片（默认输出 JSON）
ics search --project /path/to/repo --query /path/to/new_icon.png

# 人类阅读友好的文本输出
ics search --project /path/to/repo --query /path/to/new_icon.png --format text
```

---

## 命令参考

`ics` 提供三个子命令：`search`、`roots`、`cache`。

### 1. `ics search` — 图片相似度搜索

```bash
# 1) 单图查重（默认 --max-results 5，五项阈值均为 0.75）
ics search --project /path/to/repo --query /path/to/icon.png

# 2) 多图或整个参考文件夹批量查重（搜索根目录只扫描一遍，效率更高）
ics search --project /path/to/repo --query /path/to/icon_a.png --query /path/to/icon_b.svg
ics search --project /path/to/repo --query /path/to/new_icons_folder/

# 3) 跳过项目自动探测，直接扫描指定目录（可多次传 --dir；与 --project 互斥）
ics search --dir /path/to/icons_bank --query /path/to/icon.png

# 4) 在自动探测基础上追加目录、排除特定目录/文件、指定探测器
ics search --project /path/to/repo \
  --providers android,compose \
  --extra-dir /path/to/shared_assets \
  --exclude /path/to/repo/legacy \
  --query /path/to/icon.png

# 5) 调整五项阈值（0 表示关闭该项过滤；所有非零项按 AND 生效）
ics search --project /path/to/repo \
  --query /path/to/icon.png \
  --fast-hash 0.65 --visual 0.70 --gradient 0.70 --edge 0 --structural 0.70 \
  --max-results 10

# 6) 禁用缓存或指定自定义缓存目录
ics search --project /path/to/repo --query /path/to/icon.png --no-cache
ics search --project /path/to/repo --query /path/to/icon.png --cache-dir /path/to/cache
```

#### `search` 常用参数一览

| 参数 | 短参 | 默认值 | 说明 |
| --- | --- | --- | --- |
| `--project <DIR>` | `-p` | `.`（未传 `--dir` 时） | 项目根目录，启用自动资源目录探测（与 `--dir` 互斥） |
| `--query <PATH>` | `-q` | 必填，可重复 | 参考图片文件或参考文件夹路径 |
| `--dir <DIR>` | `-d` | 无，可重复 | 显式扫描目录，跳过自动探测（与 `--project` 互斥） |
| `--extra-dir <DIR>` | — | 无，可重复 | 在当前扫描范围上追加目录 |
| `--exclude <PATH>` | `-e` | 无，可重复 | 排除指定文件或目录 |
| `--providers <SPEC>` | — | `auto` | 自动探测类型：`auto` 或逗号分隔 `harmony,android,compose,kmp,generic` |
| `--max-depth <N>` | — | `6` | 文件系统自动发现子模块的最大目录深度 |
| `--max-results <N>` | `-n` | `5` | 每个查询最多返回条数；`0` 表示不限制 |
| `--fast-hash <0..1>` | — | `0.75` | 粗筛感知哈希最低阈值（`0` 关闭该项过滤） |
| `--visual <0..1>` | — | `0.75` | 浅/深背景亮度 MS-SSIM 最低阈值（`0` 关闭） |
| `--gradient <0..1>` | — | `0.75` | RGBA 内部梯度 MS-SSIM 最低阈值（`0` 关闭） |
| `--edge <0..1>` | — | `0.75` | 双向边缘 Chamfer 距离最低阈值（`0` 关闭） |
| `--structural <0..1>` | — | `0.75` | 视觉 + 梯度综合结构最低阈值（`0` 关闭） |
| `--include-self-module` | — | `false` | 参考文件夹模式下不排除参考文件夹所属模块的资源目录 |
| `--include-ignored` | — | `false` | 递归扫描时不跳过隐藏目录及 `build`/`node_modules`/`oh_modules` 等目录 |
| `--cache-dir <DIR>` | — | 系统临时目录 | 自定义缓存根目录 |
| `--no-cache` | — | `false` | 本次既不读取也不写入磁盘缓存 |
| `--threads <N>` | `-j` | 自动 `2..=6` | 并行工作线程数 |
| `--format <json\|text>` | `-f` | `json` | 输出格式 |

### 2. `ics roots` — 诊断识别出的搜索根目录

排查“某个目录有没有被自动扫到”或确认缓存存放路径：

```bash
ics roots --project /path/to/repo
ics roots --project /path/to/repo --format text
```

### 3. `ics cache` — 管理磁盘特征缓存

```bash
# 查看当前项目或全部缓存条目数与占用字节
ics cache stats --project /path/to/repo
ics cache stats --all

# 扫描并清理源文件已删除、变动或损坏的失效缓存条目
ics cache optimize --project /path/to/repo
ics cache optimize --all

# 清空当前项目或全部缓存
ics cache clear --project /path/to/repo
ics cache clear --all
```

---

## 结构化输出与退出码

默认 `--format json` 下，`stdout` 始终输出严格单行 JSON（绝不夹杂日志、进度或 Base64 图片），报错统一输出到 `stderr`。

### 单图模式响应示例（`mode: "single"`）

```json
{
  "mode": "single",
  "project_root": "C:\\workspace\\MyApp",
  "roots_count": 66,
  "query": "C:\\workspace\\MyApp\\common\\biz_ui\\src\\commonMain\\composeResources\\drawable\\ic_checked.png",
  "applied_thresholds": {
    "fast_hash": 0.75,
    "visual": 0.75,
    "gradient": 0.75,
    "edge": 0.75,
    "structural": 0.75
  },
  "matches": [
    {
      "path": "C:\\workspace\\MyApp\\app\\src\\main\\res\\drawable-xxhdpi\\ic_selected.webp",
      "module": "app",
      "format": "webp",
      "similarity": 0.9639,
      "scores": {
        "fast_hash": 0.9002,
        "visual": 0.9713,
        "gradient": 0.9507,
        "edge": 0.9983,
        "structural": 0.9641
      }
    }
  ],
  "has_more": false,
  "stats": {
    "scanned_files": 1352,
    "decoded_fast": 0,
    "cache_hits_fast": 1352,
    "cache_hits_precise": 12,
    "skipped_dirs": 0
  }
}
```

### 批量 / 文件夹模式响应示例（`mode: "batch"`）

传入多个 `--query` 或传入目录时，返回 `groups` 数组（每项对应一个参考图）：

```json
{
  "mode": "batch",
  "project_root": "C:\\workspace\\MyApp",
  "roots_count": 66,
  "applied_thresholds": { "fast_hash": 0.75, "visual": 0.75, "gradient": 0.75, "edge": 0.75, "structural": 0.75 },
  "groups": [
    {
      "query": "C:\\new_icons\\ic_home.png",
      "matches": [ ... ],
      "has_more": false
    }
  ],
  "stats": { "scanned_files": 1352, "decoded_fast": 0, "cache_hits_fast": 1352, "cache_hits_precise": 5, "skipped_dirs": 0 }
}
```

> 若 `--project` 指向一个无标准项目结构的纯图片目录，返回 JSON 会包含 `"roots_count": 0` 和 `"warnings": [...]` 提示改用 `--dir <目录>`。

### 退出码

| 退出码 | 含义 |
| --- | --- |
| `0` | 执行成功 |
| `1` | 运行时异常 |
| `2` | 参数错误（非法阈值、路径不存在、`--project` 与 `--dir` 冲突等） |
| `3` | 查询图片无法解码，或参考文件夹内无受支持的图片文件 |
| `130` | 被 `Ctrl+C` 取消 |

---

## 项目目录自动探测规则

- **何时触发**：未传 `--dir` 时对 `--project`（默认 `.`）自动探测。
- **何时跳过**：传入任意 `--dir` 时跳过自动探测，仅扫描显式指定目录。

| Provider | 识别规则 |
| --- | --- |
| `harmony` | 含 `src/*/module.json5` / `src/*/config.json` 或 `build-profile.json5` 的模块下生产 `src/*/resources`；以及 `AppScope/app.json5` 对应的 `AppScope/resources` |
| `android` | 生产 source set 下的 `src/*/res/drawable*` 与 `src/*/res/mipmap*` |
| `compose` | 生产 source set 下的 `src/*/composeResources/drawable*` 与 `mipmap*` |
| `kmp` | 生产 `*Main`（非 `main`）source set 下的 `src/*Main/resources` |
| `generic` | 生产 `src/*/resources`、`src/*/assets`、前端 `src/assets`，以及模块根下的 `resources` / `assets` / `public` / `static` |

自动排除：
- 测试 source set：`test*`、`*Test*`、`androidTest`、`ohosTest`、`unitTest`、`integrationTest`、`commonTest`、`testFixtures`。
- 隐藏目录与构建/依赖目录：所有 `.` 开头目录，以及 `build`、`generated`、`intermediates`、`node_modules`、`oh_modules`、`out`、`target`、`dist`（使用 `--dir` 递归扫描子目录时同样默认跳过，除非显式加 `--include-ignored`）。

---

## 磁盘特征缓存

- **路径优先级**：`--cache-dir <DIR>` > 环境变量 `ICS_CACHE_DIR` > 系统临时目录 `ics-cache`（Windows 为 `%TEMP%\ics-cache`）。
- **作用域隔离**：按 `--project` 规范化根路径的 SHA-256 前 12 位隔离在 `projects/p_<hash>/`；显式 `--dir` 集合隔离在 `scopes/d_<hash>/`。
- **按需缓存与自动失效**：
  - 粗筛仅写入 64px `fast` 特征；只有通过粗筛进入精排的候选才写入 128px `precise` 特征。
  - 缓存键由格式版本、特征类型、规范路径、文件大小、修改时间、创建时间与文件标识生成；源文件变动后自动重算，不误用旧特征。
  - 写入采用同目录临时文件 + 原子替换，读取或写入失败时静默回退重算，不影响搜索结果。

---

## AI Agent 集成（Codex / Antigravity / Claude Code）

仓库已内置面向 AI Agent 的 Skill 模板：[`skill/image-similarity-search/SKILL.md`](skill/image-similarity-search/SKILL.md)。

将 `ics` 放入系统 `PATH`，并将上述 Skill 复制到项目的 `.agents/skills/image-similarity-search/SKILL.md`（或 Agent 全局 skills 目录），Agent 即可在查重图片或寻找可复用图标时直接调用 `ics search` / `ics roots`。

---

## 项目结构

```text
iconscan/
├── Cargo.toml
├── README.md
├── skill/
│   └── image-similarity-search/
│       └── SKILL.md           # 配套 AI Agent Skill 模板
├── src/
│   ├── main.rs                # CLI 入口、参数编排、JSON/Text 输出与退出码
│   ├── cli.rs                 # clap 子命令与参数定义
│   ├── model.rs               # 格式、哈希、阈值、匹配结果等核心模型
│   ├── decode/
│   │   ├── mod.rs             # 统一解码器（位图魔数识别 + SVG + XML）
│   │   ├── svg.rs             # SVG 安全预检与 resvg 光栅化
│   │   └── vector_xml.rs      # 2KB <vector> 闸门与 VectorDrawable → SVG 转换器
│   ├── process/
│   │   ├── normalizer.rs      # 裁边、双三次居中归一化、亮度与 RGBA 梯度图
│   │   ├── hash.rs            # 128-bit 二维 DCT pHash 与双向 dHash
│   │   ├── ssim.rs            # 五尺度积分图 MS-SSIM
│   │   └── comparator.rs      # 精排比较、Chamfer 边缘距离与阈值短路
│   ├── detect.rs              # 纯文件系统项目/模块目录自动探测与嵌套去重
│   ├── scan.rs                # 递归流式扫描、防 symlink 循环与忽略目录过滤
│   ├── cache.rs               # 项目隔离 GZIP 磁盘特征缓存与维护操作
│   └── engine.rs              # 并行粗排/精排搜索引擎、有界 Top-K 与会话 LRU
└── tests/
    └── cli_integration.rs     # 端到端 CLI 集成测试
```

## 开发与测试

```bash
cargo test
cargo build --release
```

## 自动打包发布（GitHub Releases）

仓库已配置 [`.github/workflows/release.yml`](.github/workflows/release.yml)，支持自动跑测试并构建 **Windows (`x86_64`) + macOS (`arm64`) + Linux (`x86_64`)** 三个平台的压缩包与 `SHA256SUMS.txt`，自动创建或更新 GitHub Release：

```bash
# 推送 v* 标签即可自动触发构建与发版
git tag v0.1.0
git push origin v0.1.0
```

也可以在 GitHub 仓库的 **Actions → Release → Run workflow** 中手动触发发版。
