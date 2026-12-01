use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};

use crate::detect::DEFAULT_DISCOVERY_DEPTH;
use crate::model::MatchCriteria;

/// 项目图片与图标相似度搜索 CLI（快捷命令 `ics`）。
#[derive(Debug, Parser)]
#[command(
    name = "ics",
    version,
    about = "项目图片资源相似度搜索工具（支持 PNG/WebP/JPG/SVG/Android VectorDrawable XML）"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// 在项目或指定目录中搜索与参考图片/参考文件夹相似的本地图片
    Search(SearchArgs),
    /// 探测并输出当前项目自动识别出的资源搜索根目录
    Roots(RootsArgs),
    /// 查看、优化或清空磁盘特征缓存
    Cache(CacheArgs),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum OutputFormat {
    Json,
    Text,
}

#[derive(Debug, Args)]
pub struct SearchArgs {
    /// 项目根目录（与 --dir 互斥；未传 --dir 时默认使用当前工作目录 `.` 自动探测）
    #[arg(short = 'p', long = "project", conflicts_with = "dirs")]
    pub project: Option<PathBuf>,

    /// 查询图片或参考文件夹路径（可多次传入执行批量单遍扫描）
    #[arg(short = 'q', long = "query", required = true)]
    pub query: Vec<PathBuf>,

    /// 显式指定要扫描的资源目录（可多次传入；与 --project 互斥，指定后跳过自动探测）
    #[arg(short = 'd', long = "dir")]
    pub dirs: Vec<PathBuf>,

    /// 在自动探测结果上追加自定义扫描目录（可多次传入）
    #[arg(long = "extra-dir")]
    pub extra_dirs: Vec<PathBuf>,

    /// 排除的文件或目录路径（可多次传入）
    #[arg(short = 'e', long = "exclude")]
    pub exclude: Vec<PathBuf>,

    /// 项目目录探测器：auto（默认全部）或逗号分隔列表（harmony,android,compose,kmp,generic）
    #[arg(long = "providers", default_value = "auto")]
    pub providers: String,

    /// 文件系统自动发现子模块的最大目录深度
    #[arg(long = "max-depth", default_value_t = DEFAULT_DISCOVERY_DEPTH)]
    pub max_depth: usize,

    /// 每个查询最多返回的结果数（默认 5；0 表示不限制）
    #[arg(short = 'n', long = "max-results", default_value_t = 5)]
    pub max_results: usize,

    /// 粗筛感知哈希最低阈值（0.0..=1.0；0 表示关闭过滤）
    #[arg(long = "fast-hash", default_value_t = MatchCriteria::DEFAULT_THRESHOLD)]
    pub fast_hash: f64,

    /// 视觉亮度 MS-SSIM 最低阈值（0.0..=1.0；0 表示关闭过滤）
    #[arg(long = "visual", default_value_t = MatchCriteria::DEFAULT_THRESHOLD)]
    pub visual: f64,

    /// RGBA 内部梯度 MS-SSIM 最低阈值（0.0..=1.0；0 表示关闭过滤）
    #[arg(long = "gradient", default_value_t = MatchCriteria::DEFAULT_THRESHOLD)]
    pub gradient: f64,

    /// 双向边缘 Chamfer 距离最低阈值（0.0..=1.0；0 表示关闭过滤）
    #[arg(long = "edge", default_value_t = MatchCriteria::DEFAULT_THRESHOLD)]
    pub edge: f64,

    /// 综合结构最低阈值（0.0..=1.0；0 表示关闭过滤）
    #[arg(long = "structural", default_value_t = MatchCriteria::DEFAULT_THRESHOLD)]
    pub structural: f64,

    /// 参考文件夹查重时，不排除参考文件夹所属模块的资源目录
    #[arg(long = "include-self-module", default_value_t = false)]
    pub include_self_module: bool,

    /// 递归扫描时不跳过隐藏子目录（`.` 开头）及 build/node_modules/oh_modules 等常见忽略目录
    #[arg(long = "include-ignored", default_value_t = false)]
    pub include_ignored: bool,

    /// 自定义缓存根目录（优先级高于 ICS_CACHE_DIR 和系统临时目录）
    #[arg(long = "cache-dir")]
    pub cache_dir: Option<PathBuf>,

    /// 禁用磁盘特征缓存（本次既不读取也不写入）
    #[arg(long = "no-cache", default_value_t = false)]
    pub no_cache: bool,

    /// 并行工作线程数（默认按 CPU 核数自动限制在 2..=6）
    #[arg(short = 'j', long = "threads")]
    pub threads: Option<usize>,

    /// 输出格式（默认 json，便于 Agent 直接解析）
    #[arg(short = 'f', long = "format", value_enum, default_value_t = OutputFormat::Json)]
    pub format: OutputFormat,
}

#[derive(Debug, Args)]
pub struct RootsArgs {
    /// 项目根目录（与 --dir 互斥；未传 --dir 时默认 `.`）
    #[arg(short = 'p', long = "project", conflicts_with = "dirs")]
    pub project: Option<PathBuf>,

    /// 显式指定目录（可多次传入；与 --project 互斥，指定后跳过自动探测）
    #[arg(short = 'd', long = "dir")]
    pub dirs: Vec<PathBuf>,

    /// 在自动探测结果上追加目录（可多次传入）
    #[arg(long = "extra-dir")]
    pub extra_dirs: Vec<PathBuf>,

    /// 项目目录探测器：auto 或逗号分隔列表（harmony,android,compose,kmp,generic）
    #[arg(long = "providers", default_value = "auto")]
    pub providers: String,

    /// 文件系统自动发现子模块的最大目录深度
    #[arg(long = "max-depth", default_value_t = DEFAULT_DISCOVERY_DEPTH)]
    pub max_depth: usize,

    /// 自定义缓存根目录（仅用于展示解析后的缓存目录位置）
    #[arg(long = "cache-dir")]
    pub cache_dir: Option<PathBuf>,

    /// 输出格式（默认 json）
    #[arg(short = 'f', long = "format", value_enum, default_value_t = OutputFormat::Json)]
    pub format: OutputFormat,
}

#[derive(Debug, Args)]
pub struct CacheArgs {
    #[command(subcommand)]
    pub action: CacheAction,
}

#[derive(Debug, Subcommand)]
pub enum CacheAction {
    /// 查看缓存条目数与磁盘占用
    Stats(CacheTargetArgs),
    /// 扫描并删除源文件不存在、已变动或损坏的失效缓存条目
    Optimize(CacheTargetArgs),
    /// 清空指定作用域或全部缓存
    Clear(CacheTargetArgs),
}

#[derive(Debug, Args)]
pub struct CacheTargetArgs {
    /// 指定项目根目录（与 --dir / --all 互斥；未传时默认 `.`）
    #[arg(short = 'p', long = "project", conflicts_with_all = ["dirs", "all"])]
    pub project: Option<PathBuf>,

    /// 指定显式扫描目录集合对应的缓存作用域（与 --project / --all 互斥）
    #[arg(short = 'd', long = "dir", conflicts_with = "all")]
    pub dirs: Vec<PathBuf>,

    /// 作用于整个缓存根目录下的全部项目与作用域
    #[arg(long = "all", default_value_t = false)]
    pub all: bool,

    /// 自定义缓存根目录
    #[arg(long = "cache-dir")]
    pub cache_dir: Option<PathBuf>,

    /// 输出格式（默认 json）
    #[arg(short = 'f', long = "format", value_enum, default_value_t = OutputFormat::Json)]
    pub format: OutputFormat,
}
