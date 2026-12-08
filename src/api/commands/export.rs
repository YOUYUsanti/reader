//! 批量导出书架书籍为 txt / epub。进度通过 IPC Channel 逐章推送。

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::ipc::Channel;
use tauri_plugin_dialog::DialogExt;
use tokio::sync::{oneshot, Notify};
use tokio::task::JoinSet;

use crate::api::commands::book::{
    classify_cache_error, normalized_url_arg, resolve_book_source, CacheCancellationGuard,
    CacheCircuitBreaker, CacheFailureKind, CacheStopReason,
};
use crate::api::commands::window::TopmostRestoreGuard;
use crate::api::AppState;
use crate::error::error::{ApiResponse, AppError};
use crate::export::epub;
use crate::model::book::Book;
use crate::model::book_chapter::BookChapter;
use crate::service::book_service::{CancelSignal, CANCELLED_ERR};
use crate::service::local_epub_book::{is_local_epub_origin, is_local_epub_url};
use crate::service::local_pdf_book::{is_local_pdf_origin, is_local_pdf_url};
use crate::service::local_txt_book::{is_local_txt_origin, is_local_txt_url};
use crate::util::text::repair_encoded_url;

const EXPORT_CANCELLED_MSG: &str = "导出已取消";
const EXPORT_CANCEL_REQUEST_TTL: Duration = Duration::from_secs(60);
const EXPORT_TOC_TIMEOUT: Duration = Duration::from_secs(90);
const EXPORT_CHAPTER_TIMEOUT: Duration = Duration::from_secs(45);
const PROBE_TOC_TIMEOUT: Duration = Duration::from_secs(20);
const PROBE_CHAPTER_TIMEOUT: Duration = Duration::from_secs(15);
const PROBE_MIN_VALID_CHARS: usize = 80;

const COMMIT_STATE_RUNNING: u8 = 0;
const COMMIT_STATE_COMMITTING: u8 = 1;
const COMMIT_STATE_CANCELLED: u8 = 2;

/// 同进程最多只允许打开一个「选择导出目录」原生对话框，防止用户连点叠出孤儿框。
static PICK_FOLDER_ACTIVE: AtomicBool = AtomicBool::new(false);

/// 在不支持原子硬链接的文件系统（如 FAT32/部分网络盘）上兜底互斥发布导出文件。
static EXPORT_PUBLISH_LOCK: Lazy<Mutex<()>> = Lazy::new(|| Mutex::new(()));

struct PickFolderGuard;

impl PickFolderGuard {
    fn acquire() -> Result<Self, AppError> {
        PICK_FOLDER_ACTIVE
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .map(|_| Self)
            .map_err(|_| {
                AppError::BadRequest("目录选择窗口已打开，请先完成或取消当前选择".to_string())
            })
    }
}

impl Drop for PickFolderGuard {
    fn drop(&mut self) {
        PICK_FOLDER_ACTIVE.store(false, Ordering::SeqCst);
    }
}

/// 独立的有主非阻塞目录选择命令。
///
/// 1. 显式绑定调用窗口句柄（`.set_parent(&window)`）；
/// 2. 打开期间临时解除置顶并在离开作用域时自动恢复；
/// 3. 使用异步回调 `.pick_folder(...)` + `oneshot`，绝不阻塞 Tokio worker 线程；
/// 4. 单飞互斥，杜绝重复弹框。
#[tauri::command]
pub async fn pick_export_folder(
    window: tauri::WebviewWindow,
    app: tauri::AppHandle,
) -> Result<Option<String>, AppError> {
    let _single_flight = PickFolderGuard::acquire()?;
    let _topmost_guard = TopmostRestoreGuard::suspend_if_needed(window.clone(), app.clone());

    let (tx, rx) = oneshot::channel();
    app.dialog()
        .file()
        .set_title("选择导出目录")
        .set_parent(&window)
        .pick_folder(move |folder_path| {
            let _ = tx.send(folder_path);
        });

    let picked = rx
        .await
        .map_err(|_| AppError::BadRequest("目录选择窗口意外中断，请重试".to_string()))?;
    let Some(folder_file) = picked else {
        return Ok(None);
    };
    let folder: PathBuf = folder_file
        .into_path()
        .map_err(|e| AppError::BadRequest(format!("无法访问目录：{e}")))?;
    Ok(Some(folder.to_string_lossy().into_owned()))
}

struct ExportCancelToken {
    cancelled: CancelSignal,
    commit_state: AtomicU8,
    notify: Notify,
}

impl ExportCancelToken {
    fn new() -> Self {
        Self {
            cancelled: Arc::new(AtomicBool::new(false)),
            commit_state: AtomicU8::new(COMMIT_STATE_RUNNING),
            notify: Notify::new(),
        }
    }

    fn cancel_signal(&self) -> CancelSignal {
        Arc::clone(&self.cancelled)
    }

    /// 请求取消导出。无论当前是否正在提交已写好的临时文件，都会置位 `cancelled` 并唤醒等待者。
    /// 若当前处于可取消阶段则返回 `true`，若该书正好已进入不可逆提交阶段则返回 `false`（下一本书仍会立刻停下）。
    fn cancel(&self) -> bool {
        self.cancelled.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
        match self.commit_state.compare_exchange(
            COMMIT_STATE_RUNNING,
            COMMIT_STATE_CANCELLED,
            Ordering::SeqCst,
            Ordering::SeqCst,
        ) {
            Ok(_) => true,
            Err(COMMIT_STATE_CANCELLED) => true,
            Err(_) => false,
        }
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
            || self.commit_state.load(Ordering::SeqCst) == COMMIT_STATE_CANCELLED
    }

    /// 与取消互斥的提交门禁：仅当尚未取消时才允许进入最终文件发布阶段。
    fn try_begin_commit(&self) -> bool {
        if self.cancelled.load(Ordering::SeqCst) {
            self.commit_state
                .store(COMMIT_STATE_CANCELLED, Ordering::SeqCst);
            return false;
        }
        self.commit_state
            .compare_exchange(
                COMMIT_STATE_RUNNING,
                COMMIT_STATE_COMMITTING,
                Ordering::SeqCst,
                Ordering::SeqCst,
            )
            .is_ok()
    }

    /// 结束单本书的文件提交阶段：若提交期间收到了取消请求则切入 `CANCELLED`，否则回到 `RUNNING`。
    fn finish_commit(&self) {
        let next = if self.cancelled.load(Ordering::SeqCst) {
            COMMIT_STATE_CANCELLED
        } else {
            COMMIT_STATE_RUNNING
        };
        let _ = self.commit_state.compare_exchange(
            COMMIT_STATE_COMMITTING,
            next,
            Ordering::SeqCst,
            Ordering::SeqCst,
        );
    }

    async fn wait_cancelled(&self) {
        loop {
            if self.is_cancelled() {
                return;
            }
            tokio::select! {
                _ = self.notify.notified() => {}
                _ = tokio::time::sleep(Duration::from_millis(100)) => {}
            }
        }
    }
}

struct ExportRegistry {
    active: HashMap<String, Arc<ExportCancelToken>>,
    early_cancels: HashMap<String, Instant>,
}

impl ExportRegistry {
    fn new() -> Self {
        Self {
            active: HashMap::new(),
            early_cancels: HashMap::new(),
        }
    }

    fn prune_stale(&mut self) {
        let now = Instant::now();
        self.early_cancels.retain(|_, recorded_at| {
            now.saturating_duration_since(*recorded_at) < EXPORT_CANCEL_REQUEST_TTL
        });
    }
}

/// 单锁管理运行中导出任务与提前到达的取消请求，彻底消除双锁 TOCTOU 丢取消竞态。
static EXPORT_REGISTRY: Lazy<Mutex<ExportRegistry>> =
    Lazy::new(|| Mutex::new(ExportRegistry::new()));

struct ExportCancellationGuard {
    token: Arc<ExportCancelToken>,
    registered: Option<(String, Arc<ExportCancelToken>)>,
}

impl ExportCancellationGuard {
    fn register(task_id: Option<&str>) -> Self {
        let Some(id) = task_id.map(str::trim).filter(|id| !id.is_empty()) else {
            return Self {
                token: Arc::new(ExportCancelToken::new()),
                registered: None,
            };
        };
        let token = Arc::new(ExportCancelToken::new());
        {
            let mut reg = EXPORT_REGISTRY
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            reg.prune_stale();
            if reg.early_cancels.remove(id).is_some() {
                token.cancel();
            }
            if let Some(previous) = reg.active.insert(id.to_string(), token.clone()) {
                previous.cancel();
            }
        }
        Self {
            token: token.clone(),
            registered: Some((id.to_string(), token)),
        }
    }

    fn token(&self) -> Arc<ExportCancelToken> {
        self.token.clone()
    }

    fn is_cancelled(&self) -> bool {
        self.token.is_cancelled()
    }
}

impl Drop for ExportCancellationGuard {
    fn drop(&mut self) {
        let Some((key, token)) = self.registered.take() else {
            return;
        };
        let mut reg = EXPORT_REGISTRY
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let still_ours = reg
            .active
            .get(&key)
            .map(|current| Arc::ptr_eq(current, &token))
            .unwrap_or(false);
        if still_ours {
            reg.active.remove(&key);
            reg.early_cancels.remove(&key);
        }
    }
}

fn request_export_cancel(task_id: &str) -> bool {
    let trimmed = task_id.trim();
    if trimmed.is_empty() {
        return false;
    }
    let mut reg = EXPORT_REGISTRY
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    reg.prune_stale();
    if let Some(token) = reg.active.get(trimmed).cloned() {
        token.cancel();
        true
    } else {
        reg.early_cancels
            .insert(trimmed.to_string(), Instant::now());
        false
    }
}

/// 保证后台 `tokio::spawn` 任务即使意外 panic，也必定通知前端退出等待态，绝不永久卡在 0%。
struct ExportTaskCompletionGuard {
    on_event: Channel<Value>,
    completed: bool,
}

impl ExportTaskCompletionGuard {
    fn new(on_event: Channel<Value>) -> Self {
        Self {
            on_event,
            completed: false,
        }
    }

    fn mark_completed(&mut self) {
        self.completed = true;
    }
}

impl Drop for ExportTaskCompletionGuard {
    fn drop(&mut self) {
        if !self.completed {
            let _ = self.on_event.send(json!({
                "event": "error",
                "errorMsg": "导出任务异常中断，请重试",
            }));
        }
    }
}

/// 临时文件兜底清理守卫：在未正式发布前（取消/报错/panic），自动删除 `.tmp` 文件。
struct TempFileCleanupGuard {
    path: Option<PathBuf>,
}

impl TempFileCleanupGuard {
    fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    fn disarm(&mut self) {
        self.path = None;
    }
}

impl Drop for TempFileCleanupGuard {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = fs::remove_file(path);
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CancelExportBooksRequest {
    pub task_id: String,
}

#[tauri::command]
pub async fn cancel_export_books(
    req: CancelExportBooksRequest,
) -> Result<ApiResponse<Value>, AppError> {
    let cancelled = request_export_cancel(&req.task_id);
    Ok(ApiResponse::ok(json!({ "cancelled": cancelled })))
}

fn default_auto_download_missing() -> bool {
    true
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportBooksRequest {
    pub books: Vec<Book>,
    pub format: String,
    #[serde(default)]
    pub chapter_ranges: HashMap<String, String>,
    /// 前端已通过 `pick_export_folder` 选好的导出目录（必填）。
    #[serde(default)]
    pub folder: Option<String>,
    /// 前端生成的任务 ID，供 `cancel_export_books` 真正中断正在运行的导出任务。
    #[serde(default)]
    pub task_id: Option<String>,
    /// 在线书导出前若存在未缓存章节，是否自动先下载缓存再导出（默认 true）。
    /// 为 false 时，在线书仅导出本地已缓存章节，跳过未下载章节。
    #[serde(default = "default_auto_download_missing")]
    pub auto_download_missing: bool,
}

/// 校验并规整前端传入的目标导出目录。
fn validate_export_folder(raw: &str) -> Result<PathBuf, AppError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AppError::BadRequest("导出目录不能为空".to_string()));
    }
    let path = PathBuf::from(trimmed);
    if !path.is_dir() {
        return Err(AppError::BadRequest(format!(
            "导出目录不存在或不可访问：{}",
            path.display()
        )));
    }
    Ok(path)
}

/// 章节内容的获取方式: 本地书直接读文件, 在线书带 BookSource 走抓取+缓存，纯缓存模式不依赖在线书源。
#[derive(Clone)]
enum Fetcher {
    LocalTxt,
    LocalEpub,
    Online(Arc<crate::model::book_source::BookSource>),
    OnlineCacheOnly,
}

struct ExportBookResult {
    path: String,
    chapter_count: usize,
    failed_chapters: usize,
    downloaded_chapters: usize,
    cached_chapters: usize,
    skipped_uncached: usize,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct ChapterCachePartition {
    volume_indices: Vec<usize>,
    cached_indices: Vec<usize>,
    missing_indices: Vec<usize>,
}

/// 将目标导出章节划分为分卷标题、已缓存章节与未下载章节。
fn partition_chapter_indices(
    chapters: &[BookChapter],
    cached_urls: &HashSet<String>,
) -> ChapterCachePartition {
    let mut part = ChapterCachePartition::default();
    for (idx, ch) in chapters.iter().enumerate() {
        if ch.is_volume {
            part.volume_indices.push(idx);
        } else if cached_urls.contains(&ch.url) {
            part.cached_indices.push(idx);
        } else {
            part.missing_indices.push(idx);
        }
    }
    part
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct UniqueChapterGroup {
    url: String,
    title: String,
    indices: Vec<usize>,
}

/// 按章节 URL 去重分组（保留首次出现顺序与全部目录槽位），避免重复 URL 并发重抓或造成缓存清单状态矛盾。
fn group_indices_by_url(
    chapters: &[BookChapter],
    target_indices: &[usize],
) -> Vec<UniqueChapterGroup> {
    let mut groups: Vec<UniqueChapterGroup> = Vec::new();
    let mut index_by_url: HashMap<String, usize> = HashMap::new();
    for &ci in target_indices {
        let ch = &chapters[ci];
        if let Some(&pos) = index_by_url.get(&ch.url) {
            groups[pos].indices.push(ci);
        } else {
            let pos = groups.len();
            index_by_url.insert(ch.url.clone(), pos);
            groups.push(UniqueChapterGroup {
                url: ch.url.clone(),
                title: ch.title.clone(),
                indices: vec![ci],
            });
        }
    }
    groups
}

/// 决定首轮自动下载后是否对失败章节执行一次自动补漏重试：
/// - 若存在部分成功章节（说明书源可达），则对失败章做一轮重试；
/// - 若全部失败但待下载总量不超过 30 章，也做一轮重试；
/// - 若大批量（>30 章）首轮 100% 全部失败，直接结束避免加倍空等。
fn should_retry_failed_chapters(failed_count: usize, missing_total: usize) -> bool {
    if failed_count == 0 || missing_total == 0 {
        return false;
    }
    failed_count < missing_total || missing_total <= 30
}

#[tauri::command]
pub async fn export_books_sse(
    state: tauri::State<'_, AppState>,
    req: ExportBooksRequest,
    on_event: Channel<Value>,
) -> Result<(), AppError> {
    let user_ns = "default";
    let format = match req.format.as_str() {
        "txt" | "epub" => req.format.clone(),
        _ => {
            return Err(AppError::BadRequest(
                "导出格式仅支持 txt / epub".to_string(),
            ))
        }
    };
    if req.books.is_empty() {
        return Err(AppError::BadRequest("未选择书籍".to_string()));
    }

    let raw_folder = req
        .folder
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| AppError::BadRequest("请先选择导出目录".to_string()))?
        .to_string();

    let cancel_guard = ExportCancellationGuard::register(req.task_id.as_deref());
    if cancel_guard.is_cancelled() {
        let _ = on_event.send(json!({
            "event": "end",
            "total": req.books.len(),
            "succeeded": 0,
            "failed": 0,
            "cancelled": true,
        }));
        return Ok(());
    }

    // 放进 blocking 线程池做目录存在性检查并加超时保护，避免不可达网络共享目录卡住 async 运行时。
    let folder = match tokio::time::timeout(
        Duration::from_secs(10),
        tokio::task::spawn_blocking(move || validate_export_folder(&raw_folder)),
    )
    .await
    {
        Ok(joined) => joined.map_err(|e| AppError::Internal(e.into()))??,
        Err(_) => {
            return Err(AppError::BadRequest(
                "访问导出目录超时，请确认该目录可读写后重试".to_string(),
            ));
        }
    };

    if cancel_guard.is_cancelled() {
        let _ = on_event.send(json!({
            "event": "end",
            "total": req.books.len(),
            "succeeded": 0,
            "failed": 0,
            "folder": folder.to_string_lossy(),
            "cancelled": true,
        }));
        return Ok(());
    }

    let state_clone = state.inner().clone();
    let books = req.books;
    let fmt = format;
    let chapter_ranges = req.chapter_ranges;
    let auto_download_missing = req.auto_download_missing;
    let on_event_clone = on_event.clone();
    let cancel_token = cancel_guard.token();
    tokio::spawn(async move {
        let _cancel_guard = cancel_guard;
        let mut completion_guard = ExportTaskCompletionGuard::new(on_event_clone.clone());
        let total = books.len();
        let mut succeeded = 0usize;
        let mut failed = 0usize;
        let mut failed_chapters_total = 0usize;
        let mut downloaded_chapters_total = 0usize;
        let mut skipped_uncached_total = 0usize;
        let mut cancelled = false;
        for (book_index, book) in books.iter().enumerate() {
            if cancel_token.is_cancelled() {
                cancelled = true;
                break;
            }
            let book_name = book.name.clone();
            let chapter_range = chapter_ranges
                .get(&book.book_url)
                .map(String::as_str)
                .unwrap_or("");
            match export_one(
                &state_clone,
                user_ns,
                book,
                chapter_range,
                &fmt,
                &folder,
                auto_download_missing,
                &on_event_clone,
                book_index,
                &cancel_token,
            )
            .await
            {
                Ok(res) => {
                    succeeded += 1;
                    failed_chapters_total += res.failed_chapters;
                    downloaded_chapters_total += res.downloaded_chapters;
                    skipped_uncached_total += res.skipped_uncached;
                    let _ = on_event_clone.send(json!({
                        "event": "book_done",
                        "bookIndex": book_index,
                        "bookName": book_name,
                        "path": res.path,
                        "chapters": res.chapter_count,
                        "failedChapters": res.failed_chapters,
                        "downloadedChapters": res.downloaded_chapters,
                        "cachedChapters": res.cached_chapters,
                        "skippedUncached": res.skipped_uncached,
                    }));
                }
                Err(err) => {
                    let raw_msg = err.raw_error_string();
                    // 用户取消静默退出, 其它失败逐书可见并附带结构化停因。
                    let is_cancel = cancel_token.is_cancelled()
                        || raw_msg.contains(EXPORT_CANCELLED_MSG)
                        || raw_msg.contains(CANCELLED_ERR)
                        || raw_msg.contains("操作已取消");
                    if is_cancel {
                        cancelled = true;
                        break;
                    }
                    failed += 1;
                    let _ = on_event_clone.send(build_book_failed_payload(book_index, book, &err));
                }
            }
        }
        let _ = on_event_clone.send(json!({
            "event": "end",
            "total": total,
            "succeeded": succeeded,
            "failed": failed,
            "failedChapters": failed_chapters_total,
            "downloadedChapters": downloaded_chapters_total,
            "skippedUncached": skipped_uncached_total,
            "folder": folder.to_string_lossy(),
            "cancelled": cancelled,
        }));
        completion_guard.mark_completed();
    });
    Ok(())
}

const EXPORT_CONCURRENCY: usize = 16;
const EXPORT_ONLINE_CONCURRENCY: usize = 8;

#[derive(Debug, Clone, PartialEq, Eq)]
struct ExportCircuitStop {
    stop_reason: CacheStopReason,
    circuit_reason: String,
}

#[derive(Debug)]
enum ExportOneError {
    CircuitOpen {
        stop_reason: CacheStopReason,
        circuit_reason: String,
        cached_chapters: usize,
        message: String,
    },
    Other(AppError),
}

impl From<AppError> for ExportOneError {
    fn from(err: AppError) -> Self {
        Self::Other(err)
    }
}

impl ExportOneError {
    fn raw_error_string(&self) -> String {
        match self {
            Self::CircuitOpen { message, .. } => message.clone(),
            Self::Other(err) => err.to_string(),
        }
    }
}

fn clean_export_error_message(err: &AppError) -> String {
    match err {
        AppError::BadRequest(msg) | AppError::NotFound(msg) => msg.clone(),
        other => other.to_string(),
    }
}

fn classify_other_export_error(err: &AppError) -> (Option<CacheStopReason>, Option<String>) {
    match classify_cache_error(err) {
        CacheFailureKind::RateLimited { retry_after } => {
            let suffix = retry_after
                .as_deref()
                .map(|val| format!("（建议等待 {val}）"))
                .unwrap_or_default();
            (
                Some(CacheStopReason::CircuitOpen),
                Some(format!("检测到书源限流 (HTTP 429){suffix}，已自动停止")),
            )
        }
        CacheFailureKind::AuthRequired => (
            Some(CacheStopReason::CircuitOpen),
            Some("检测到书源访问受限或需登录 (HTTP 401/403)，已自动停止".to_string()),
        ),
        CacheFailureKind::LocalIo => (
            Some(CacheStopReason::LocalError),
            Some("本地磁盘写入失败，已自动停止，请检查磁盘空间或文件权限".to_string()),
        ),
        _ => (None, None),
    }
}

fn build_book_failed_payload(book_index: usize, book: &Book, err: &ExportOneError) -> Value {
    match err {
        ExportOneError::CircuitOpen {
            stop_reason,
            circuit_reason,
            cached_chapters,
            message,
        } => json!({
            "event": "book_failed",
            "bookIndex": book_index,
            "bookName": book.name,
            "bookUrl": book.book_url,
            "origin": book.origin,
            "error": message,
            "stopReason": stop_reason.as_str(),
            "circuitReason": circuit_reason,
            "cachedChapters": cached_chapters,
            "cancelled": false,
        }),
        ExportOneError::Other(app_err) => {
            let (stop_reason, circuit_reason) = classify_other_export_error(app_err);
            json!({
                "event": "book_failed",
                "bookIndex": book_index,
                "bookName": book.name,
                "bookUrl": book.book_url,
                "origin": book.origin,
                "error": clean_export_error_message(app_err),
                "stopReason": stop_reason.map(CacheStopReason::as_str),
                "circuitReason": circuit_reason,
                "cancelled": false,
            })
        }
    }
}

struct OnlineBatchDownloadOutcome {
    succeeded_urls: Vec<String>,
    failed_groups: Vec<(UniqueChapterGroup, String)>,
    downloaded_chapters: usize,
    circuit_stop: Option<ExportCircuitStop>,
}

#[derive(Debug, PartialEq, Eq)]
enum ExportBreakerStep {
    Success,
    Cancelled,
    Failure {
        reason: String,
        trip: Option<ExportCircuitStop>,
    },
}

fn step_export_breaker(
    breaker: &mut CacheCircuitBreaker,
    res: &Result<String, AppError>,
) -> ExportBreakerStep {
    match res {
        Ok(_) => {
            breaker.record_success();
            ExportBreakerStep::Success
        }
        Err(err) => {
            let kind = classify_cache_error(err);
            if kind == CacheFailureKind::Cancelled {
                return ExportBreakerStep::Cancelled;
            }
            let trip = breaker
                .record_failure(&kind)
                .map(|(stop_reason, circuit_reason)| ExportCircuitStop {
                    stop_reason,
                    circuit_reason,
                });
            ExportBreakerStep::Failure {
                reason: err.to_string(),
                trip,
            }
        }
    }
}

fn merge_retry_failed_groups(
    pass1_failed: Vec<(UniqueChapterGroup, String)>,
    pass2_succeeded_urls: &[String],
    pass2_failed: Vec<(UniqueChapterGroup, String)>,
) -> Vec<(UniqueChapterGroup, String)> {
    let succeeded_set: HashSet<&str> = pass2_succeeded_urls.iter().map(String::as_str).collect();
    let updated_reasons: HashMap<String, String> = pass2_failed
        .into_iter()
        .map(|(g, reason)| (g.url, reason))
        .collect();
    pass1_failed
        .into_iter()
        .filter(|(g, _)| !succeeded_set.contains(g.url.as_str()))
        .map(|(g, old_reason)| {
            let reason = updated_reasons.get(&g.url).cloned().unwrap_or(old_reason);
            (g, reason)
        })
        .collect()
}

fn should_abort_batch_as_cancelled(
    export_cancelled: bool,
    external_cancelled: bool,
    circuit_stop: &Option<ExportCircuitStop>,
    cancel_flag_set: bool,
) -> bool {
    export_cancelled
        || (circuit_stop.is_none() && (external_cancelled || cancel_flag_set))
}

/// 按唯一 URL 并发下载一批缺失在线章节并写入本地缓存，再回填该 URL 对应的全部目录槽位；
/// 内置与缓存管理一致的智能熔断器，中途取消或熔断时等待在途任务排空并带回已成功下载的 URL 列表。
#[allow(clippy::too_many_arguments)]
async fn download_online_chapters_batch(
    state: &AppState,
    user_ns: &str,
    book: &Book,
    source: &Arc<crate::model::book_source::BookSource>,
    chapters: &[BookChapter],
    target_groups: &[UniqueChapterGroup],
    results: &mut [Option<(String, String)>],
    stage: &str,
    base_done: usize,
    total: usize,
    missing_total: usize,
    initial_downloaded: usize,
    on_event: &Channel<Value>,
    book_index: usize,
    cancel: &ExportCancelToken,
    cancel_signal: &CancelSignal,
    commit_lock: Option<Arc<tokio::sync::Mutex<()>>>,
) -> Result<OnlineBatchDownloadOutcome, (AppError, Vec<String>)> {
    let mut tasks: JoinSet<(usize, Result<String, AppError>)> = JoinSet::new();
    let mut next_pos = 0usize;
    let mut completed_chapters = 0usize;
    let mut downloaded_chapters = 0usize;
    let mut failed_chapter_count = 0usize;
    let mut succeeded_urls = Vec::new();
    let mut failed_groups: Vec<(UniqueChapterGroup, String)> = Vec::new();
    let mut breaker = CacheCircuitBreaker::default();
    let mut circuit_stop: Option<ExportCircuitStop> = None;
    let mut external_cancelled = false;
    let mut user_cancelled = cancel.is_cancelled();
    let is_retry = stage == "retrying";
    let retry_chapter_total: usize = target_groups.iter().map(|g| g.indices.len()).sum();

    if user_cancelled || cancel_signal.load(Ordering::Acquire) {
        cancel_signal.store(true, Ordering::SeqCst);
        return Err((
            AppError::BadRequest(EXPORT_CANCELLED_MSG.to_string()),
            succeeded_urls,
        ));
    }

    while (circuit_stop.is_none()
        && !user_cancelled
        && !external_cancelled
        && next_pos < target_groups.len())
        || !tasks.is_empty()
    {
        if !user_cancelled && cancel.is_cancelled() {
            user_cancelled = true;
            cancel_signal.store(true, Ordering::SeqCst);
        }
        if !external_cancelled
            && circuit_stop.is_none()
            && !user_cancelled
            && cancel_signal.load(Ordering::Acquire)
        {
            external_cancelled = true;
        }

        while circuit_stop.is_none()
            && !user_cancelled
            && !external_cancelled
            && tasks.len() < EXPORT_ONLINE_CONCURRENCY
            && next_pos < target_groups.len()
        {
            let group_idx = next_pos;
            let group = &target_groups[group_idx];
            let svc = state.clone();
            let user_ns_owned = user_ns.to_string();
            let book_url_owned = book.book_url.clone();
            let source_clone = Arc::clone(source);
            let ch_url = group.url.clone();
            let chapter_cancel = cancel_signal.clone();
            let worker_commit_lock = commit_lock.clone();
            tasks.spawn(async move {
                let content = match tokio::time::timeout(
                    EXPORT_CHAPTER_TIMEOUT,
                    svc.book_service.get_content_strict_cancellable(
                        &user_ns_owned,
                        &book_url_owned,
                        source_clone.as_ref(),
                        &ch_url,
                        Some(&chapter_cancel),
                        worker_commit_lock.as_ref(),
                    ),
                )
                .await
                {
                    Ok(res) => res,
                    Err(_) => Err(AppError::BadRequest(format!(
                        "章节下载超时（{} 秒）",
                        EXPORT_CHAPTER_TIMEOUT.as_secs()
                    ))),
                };
                (group_idx, content)
            });
            next_pos += 1;
        }

        if tasks.is_empty() {
            break;
        }

        let res = if user_cancelled {
            match tasks.join_next().await {
                Some(Ok(r)) => r,
                Some(Err(join_err)) => {
                    tracing::warn!("export chapter download task join error: {join_err}");
                    continue;
                }
                None => break,
            }
        } else {
            tokio::select! {
                _ = cancel.wait_cancelled() => {
                    user_cancelled = true;
                    cancel_signal.store(true, Ordering::SeqCst);
                    continue;
                }
                joined = tasks.join_next() => match joined {
                    Some(Ok(r)) => r,
                    Some(Err(join_err)) => {
                        if circuit_stop.is_none() && !external_cancelled {
                            completed_chapters += 1;
                        }
                        tracing::warn!("export chapter download task join error: {join_err}");
                        continue;
                    }
                    None => break,
                },
            }
        };

        let (group_idx, content_res) = res;
        let group = &target_groups[group_idx];
        let slot_count = group.indices.len();

        match step_export_breaker(&mut breaker, &content_res) {
            ExportBreakerStep::Success => {
                completed_chapters += slot_count;
                if let Ok(c) = content_res {
                    let plain = crate::export::html_to_plain_text(&c);
                    for &ci in &group.indices {
                        results[ci] = Some((chapters[ci].title.clone(), plain.clone()));
                    }
                    succeeded_urls.push(group.url.clone());
                    downloaded_chapters += slot_count;
                }
            }
            ExportBreakerStep::Cancelled => {
                if !user_cancelled && cancel.is_cancelled() {
                    user_cancelled = true;
                } else if circuit_stop.is_none() && !user_cancelled {
                    external_cancelled = true;
                }
                continue;
            }
            ExportBreakerStep::Failure { reason, trip } => {
                if !user_cancelled && cancel.is_cancelled() {
                    user_cancelled = true;
                    cancel_signal.store(true, Ordering::SeqCst);
                    continue;
                }
                completed_chapters += slot_count;
                tracing::debug!(
                    "export chapter download failed (stage={stage}, url={}, title={}): {reason}",
                    group.url,
                    group.title
                );
                failed_chapter_count += slot_count;
                failed_groups.push((group.clone(), reason));
                if circuit_stop.is_none() && !user_cancelled && !external_cancelled {
                    if let Some(stop) = trip {
                        circuit_stop = Some(stop);
                        cancel_signal.store(true, Ordering::SeqCst);
                    }
                }
            }
        }

        let done = (base_done + completed_chapters).min(total);
        let failed_so_far = if is_retry {
            retry_chapter_total.saturating_sub(downloaded_chapters)
        } else {
            failed_chapter_count
        };
        let _ = on_event.send(json!({
            "event": "progress",
            "bookIndex": book_index,
            "bookName": book.name,
            "done": done,
            "total": total,
            "stage": stage,
            "missingCount": missing_total,
            "downloadedCount": initial_downloaded + downloaded_chapters,
            "failedChapters": failed_so_far,
            "chapterTitle": group.title,
        }));
    }

    if should_abort_batch_as_cancelled(
        user_cancelled || cancel.is_cancelled(),
        external_cancelled,
        &circuit_stop,
        cancel_signal.load(Ordering::Acquire),
    ) {
        return Err((
            AppError::BadRequest(EXPORT_CANCELLED_MSG.to_string()),
            succeeded_urls,
        ));
    }

    Ok(OnlineBatchDownloadOutcome {
        succeeded_urls,
        failed_groups,
        downloaded_chapters,
        circuit_stop,
    })
}

#[allow(clippy::too_many_arguments)]
async fn export_one(
    state: &AppState,
    user_ns: &str,
    book: &Book,
    chapter_range: &str,
    format: &str,
    folder: &Path,
    auto_download_missing: bool,
    on_event: &Channel<Value>,
    book_index: usize,
    cancel: &ExportCancelToken,
) -> Result<ExportBookResult, ExportOneError> {
    if cancel.is_cancelled() {
        return Err(AppError::BadRequest(EXPORT_CANCELLED_MSG.to_string()).into());
    }

    // 显式推送目录解析阶段 ACK，让前端显示后端真实阶段而非猜测文案。
    let _ = on_event.send(json!({
        "event": "progress",
        "bookIndex": book_index,
        "bookName": book.name,
        "done": 0,
        "total": 0,
        "stage": "toc",
        "chapterTitle": "正在解析书籍目录…",
    }));

    let cancel_signal = cancel.cancel_signal();

    // 1. 解析章节目录与内容获取方式（支持中途取消立刻唤醒 + 超时兜底；纯缓存模式优先离线读本地清单）。
    let (all_chapters, fetcher) = tokio::select! {
        _ = cancel.wait_cancelled() => {
            return Err(AppError::BadRequest(EXPORT_CANCELLED_MSG.to_string()).into());
        }
        res = tokio::time::timeout(
            EXPORT_TOC_TIMEOUT,
            resolve_chapters(state, user_ns, book, auto_download_missing, &cancel_signal),
        ) => {
            match res {
                Ok(inner) => inner?,
                Err(_) => {
                    return Err(AppError::BadRequest(format!(
                        "解析目录超时（超过 {} 秒），请检查书源或网络后重试",
                        EXPORT_TOC_TIMEOUT.as_secs()
                    )).into());
                }
            }
        }
    };
    if cancel.is_cancelled() {
        return Err(AppError::BadRequest(EXPORT_CANCELLED_MSG.to_string()).into());
    }

    // 在线书同步一次完整目录到缓存清单，保证导出补下的章节与「缓存管理」完全互通。
    if matches!(fetcher, Fetcher::Online(_)) {
        if let Err(err) = state
            .book_service
            .rebuild_cache_manifest(user_ns, book, &all_chapters)
            .await
        {
            tracing::warn!("export rebuild_cache_manifest failed: {err}");
        }
        if cancel.is_cancelled() {
            return Err(AppError::BadRequest(EXPORT_CANCELLED_MSG.to_string()).into());
        }
    }

    let chapters = if chapter_range.trim().is_empty() {
        all_chapters
    } else {
        let indices = parse_chapter_ranges(chapter_range, all_chapters.len())
            .map_err(AppError::BadRequest)?;
        if indices.is_empty() {
            return Err(AppError::BadRequest("自定义章节为空".to_string()).into());
        }
        indices
            .into_iter()
            .filter_map(|index| all_chapters.get(index).cloned())
            .collect()
    };
    if chapters.is_empty() {
        return Err(AppError::BadRequest("该书无章节, 无法导出".to_string()).into());
    }

    let total = chapters.len();
    let mut results: Vec<Option<(String, String)>> = vec![None; total];
    let mut failed_chapters = 0usize;
    let mut downloaded_chapters = 0usize;
    let cached_chapters: usize;
    let mut skipped_uncached = 0usize;

    match &fetcher {
        Fetcher::Online(source) => {
            let non_volume_urls: Vec<String> = chapters
                .iter()
                .filter(|ch| !ch.is_volume)
                .map(|ch| ch.url.clone())
                .collect();
            let exportable_total = non_volume_urls.len();
            if exportable_total == 0 {
                return Err(AppError::BadRequest(
                    "所选范围内没有可导出的正文章节".to_string(),
                ).into());
            }
            let cached_set: HashSet<String> = state
                .book_service
                .cached_chapter_urls(user_ns, &book.book_url, &non_volume_urls)
                .await
                .unwrap_or_default()
                .into_iter()
                .collect();
            let partition = partition_chapter_indices(&chapters, &cached_set);
            cached_chapters = partition.cached_indices.len();

            for &ci in &partition.volume_indices {
                results[ci] = Some((chapters[ci].title.clone(), String::new()));
            }

            // 2a. 若有未下载章节，按唯一 URL 先自动下载并写入本地缓存（已缓存章节跳过不重复下载）。
            let missing_total = partition.missing_indices.len();
            let missing_groups = group_indices_by_url(&chapters, &partition.missing_indices);
            let mut all_succeeded_urls: Vec<String> = Vec::new();

            if !missing_groups.is_empty() {
                let book_cache_guard = CacheCancellationGuard::register(&book.book_url)?;
                let batch_cancel_signal = book_cache_guard.flag();
                let batch_commit_lock = Some(book_cache_guard.commit_lock());

                let _ = on_event.send(json!({
                    "event": "progress",
                    "bookIndex": book_index,
                    "bookName": book.name,
                    "done": cached_chapters,
                    "total": total,
                    "stage": "downloading",
                    "cachedCount": cached_chapters,
                    "missingCount": missing_total,
                    "downloadedCount": 0,
                    "failedChapters": 0,
                    "chapterTitle": format!("检测到 {missing_total} 章未下载，正在自动下载…"),
                }));

                let pass1 = match download_online_chapters_batch(
                    state,
                    user_ns,
                    book,
                    source,
                    &chapters,
                    &missing_groups,
                    &mut results,
                    "downloading",
                    cached_chapters,
                    total,
                    missing_total,
                    0,
                    on_event,
                    book_index,
                    cancel,
                    &batch_cancel_signal,
                    batch_commit_lock.clone(),
                )
                .await
                {
                    Ok(outcome) => outcome,
                    Err((err, partial_ok)) => {
                        state
                            .book_service
                            .clear_chapter_cache_failures(user_ns, &book.book_url, &partial_ok)
                            .await;
                        return Err(err.into());
                    }
                };
                all_succeeded_urls.extend(pass1.succeeded_urls);
                downloaded_chapters += pass1.downloaded_chapters;
                let mut final_failed_groups = pass1.failed_groups;
                let mut circuit_stop = pass1.circuit_stop;

                // 2b. 仅在未触发智能熔断且首轮存在部分成功或小批量时做一次补漏重试。
                let pass1_failed_chapters: usize = final_failed_groups
                    .iter()
                    .map(|(g, _)| g.indices.len())
                    .sum();
                if circuit_stop.is_none()
                    && !cancel.is_cancelled()
                    && should_retry_failed_chapters(pass1_failed_chapters, missing_total)
                {
                    let retry_groups: Vec<UniqueChapterGroup> = final_failed_groups
                        .iter()
                        .map(|(g, _)| g.clone())
                        .collect();
                    let _ = on_event.send(json!({
                        "event": "progress",
                        "bookIndex": book_index,
                        "bookName": book.name,
                        "done": total.saturating_sub(pass1_failed_chapters),
                        "total": total,
                        "stage": "retrying",
                        "missingCount": missing_total,
                        "downloadedCount": downloaded_chapters,
                        "failedChapters": pass1_failed_chapters,
                        "chapterTitle": format!("正在自动重试 {pass1_failed_chapters} 章下载失败的章节…"),
                    }));

                    tokio::select! {
                        _ = cancel.wait_cancelled() => {
                            state
                                .book_service
                                .clear_chapter_cache_failures(user_ns, &book.book_url, &all_succeeded_urls)
                                .await;
                            return Err(AppError::BadRequest(EXPORT_CANCELLED_MSG.to_string()).into());
                        }
                        _ = tokio::time::sleep(Duration::from_millis(250)) => {}
                    }

                    let pass2 = match download_online_chapters_batch(
                        state,
                        user_ns,
                        book,
                        source,
                        &chapters,
                        &retry_groups,
                        &mut results,
                        "retrying",
                        total.saturating_sub(pass1_failed_chapters),
                        total,
                        missing_total,
                        downloaded_chapters,
                        on_event,
                        book_index,
                        cancel,
                        &batch_cancel_signal,
                        batch_commit_lock,
                    )
                    .await
                    {
                        Ok(outcome) => outcome,
                        Err((err, partial_ok)) => {
                            all_succeeded_urls.extend(partial_ok);
                            state
                                .book_service
                                .clear_chapter_cache_failures(
                                    user_ns,
                                    &book.book_url,
                                    &all_succeeded_urls,
                                )
                                .await;
                            return Err(err.into());
                        }
                    };
                    all_succeeded_urls.extend(pass2.succeeded_urls.iter().cloned());
                    downloaded_chapters += pass2.downloaded_chapters;
                    final_failed_groups = merge_retry_failed_groups(
                        final_failed_groups,
                        &pass2.succeeded_urls,
                        pass2.failed_groups,
                    );
                    if pass2.circuit_stop.is_some() {
                        circuit_stop = pass2.circuit_stop;
                    }
                }

                // 将本次自动下载结果同步回缓存清单，失败章也可在缓存管理中直接重试。
                state
                    .book_service
                    .clear_chapter_cache_failures(user_ns, &book.book_url, &all_succeeded_urls)
                    .await;
                let failed_manifest_entries: Vec<(BookChapter, String)> = final_failed_groups
                    .iter()
                    .filter_map(|(group, reason)| {
                        group
                            .indices
                            .first()
                            .map(|&ci| (chapters[ci].clone(), reason.clone()))
                    })
                    .collect();
                state
                    .book_service
                    .record_chapter_cache_failures(
                        user_ns,
                        &book.book_url,
                        &failed_manifest_entries,
                        false,
                    )
                    .await;
                drop(book_cache_guard);

                if let Some(stop) = circuit_stop {
                    let preserved = cached_chapters + downloaded_chapters;
                    let message = if stop.stop_reason == CacheStopReason::LocalError {
                        format!(
                            "导出自动下载已停止：{}。已保留本地 {preserved} 章缓存未丢失",
                            stop.circuit_reason
                        )
                    } else {
                        format!(
                            "导出自动下载已熔断停止：{}。已保留本地 {preserved} 章缓存未丢失；可直接换书源重导，或仅导出已缓存章节",
                            stop.circuit_reason
                        )
                    };
                    return Err(ExportOneError::CircuitOpen {
                        stop_reason: stop.stop_reason,
                        circuit_reason: stop.circuit_reason,
                        cached_chapters: preserved,
                        message,
                    });
                }

                for (group, _) in &final_failed_groups {
                    for &ci in &group.indices {
                        results[ci] = Some((chapters[ci].title.clone(), String::new()));
                        failed_chapters += 1;
                    }
                }
            }

            // 2c. 读取本地已缓存章节（已全部缓存时逐章汇报进度，刚补下完则快速汇总）。
            if !partition.cached_indices.is_empty() {
                let cached_only_progress = missing_total == 0;
                if cached_only_progress {
                    let _ = on_event.send(json!({
                        "event": "progress",
                        "bookIndex": book_index,
                        "bookName": book.name,
                        "done": 0,
                        "total": total,
                        "stage": "content",
                        "cachedCount": cached_chapters,
                        "missingCount": 0,
                        "downloadedCount": 0,
                        "failedChapters": failed_chapters,
                        "chapterTitle": "本地缓存已就绪，正在读取章节…",
                    }));
                } else {
                    let _ = on_event.send(json!({
                        "event": "progress",
                        "bookIndex": book_index,
                        "bookName": book.name,
                        "done": total,
                        "total": total,
                        "stage": "content",
                        "cachedCount": cached_chapters,
                        "missingCount": missing_total,
                        "downloadedCount": downloaded_chapters,
                        "failedChapters": failed_chapters,
                        "chapterTitle": "下载完成，正在汇总本地缓存章节…",
                    }));
                }

                for (step, &ci) in partition.cached_indices.iter().enumerate() {
                    if cancel.is_cancelled() {
                        return Err(AppError::BadRequest(EXPORT_CANCELLED_MSG.to_string()).into());
                    }
                    let ch = &chapters[ci];
                    let content_res = match tokio::time::timeout(
                        EXPORT_CHAPTER_TIMEOUT,
                        state.book_service.get_content_cancellable(
                            user_ns,
                            &book.book_url,
                            source.as_ref(),
                            &ch.url,
                            Some(&cancel_signal),
                        ),
                    )
                    .await
                    {
                        Ok(res) => res,
                        Err(_) => Err(AppError::BadRequest(format!(
                            "读取章节超时（{} 秒）",
                            EXPORT_CHAPTER_TIMEOUT.as_secs()
                        ))),
                    };
                    let text = match content_res {
                        Ok(c) => crate::export::html_to_plain_text(&c),
                        Err(err) => {
                            if cancel.is_cancelled() {
                                return Err(AppError::BadRequest(
                                    EXPORT_CANCELLED_MSG.to_string(),
                                ).into());
                            }
                            failed_chapters += 1;
                            tracing::debug!(
                                "export cached chapter read failed (ci={ci}, title={}): {err}",
                                ch.title
                            );
                            String::new()
                        }
                    };
                    results[ci] = Some((ch.title.clone(), text));
                    if cached_only_progress {
                        let done = (step + 1 + partition.volume_indices.len()).min(total);
                        let _ = on_event.send(json!({
                            "event": "progress",
                            "bookIndex": book_index,
                            "bookName": book.name,
                            "done": done,
                            "total": total,
                            "stage": "content",
                            "cachedCount": cached_chapters,
                            "missingCount": 0,
                            "downloadedCount": 0,
                            "failedChapters": failed_chapters,
                            "chapterTitle": ch.title,
                        }));
                    }
                }
            }

            // 兜底统计任何因异常未能填槽的非分卷章节。
            let missing_slots = chapters
                .iter()
                .enumerate()
                .filter(|(idx, ch)| !ch.is_volume && results[*idx].is_none())
                .count();
            failed_chapters = failed_chapters.saturating_add(missing_slots);

            if failed_chapters >= exportable_total {
                return Err(AppError::BadRequest(format!(
                    "全部 {exportable_total} 章正文下载失败，未写入空文件，请检查书源或网络"
                )).into());
            }
        }
        Fetcher::OnlineCacheOnly => {
            // 仅导出本地已缓存章节，跳过未下载章节（完全离线，不依赖书源与正文网络请求）。
            let non_volume_urls: Vec<String> = chapters
                .iter()
                .filter(|ch| !ch.is_volume)
                .map(|ch| ch.url.clone())
                .collect();
            let exportable_total = non_volume_urls.len();
            if exportable_total == 0 {
                return Err(AppError::BadRequest(
                    "所选范围内没有可导出的正文章节".to_string(),
                ).into());
            }
            let cached_set: HashSet<String> = state
                .book_service
                .cached_chapter_urls(user_ns, &book.book_url, &non_volume_urls)
                .await
                .unwrap_or_default()
                .into_iter()
                .collect();
            let partition = partition_chapter_indices(&chapters, &cached_set);
            skipped_uncached = partition.missing_indices.len();
            if partition.cached_indices.is_empty() {
                return Err(AppError::BadRequest(
                    "该书暂无本地已下载章节，请开启「导出前自动下载未缓存章节」后再试"
                        .to_string(),
                ).into());
            }
            let cached_total = partition.cached_indices.len();
            let _ = on_event.send(json!({
                "event": "progress",
                "bookIndex": book_index,
                "bookName": book.name,
                "done": 0,
                "total": cached_total,
                "stage": "content",
                "cachedCount": cached_total,
                "missingCount": skipped_uncached,
                "downloadedCount": 0,
                "failedChapters": 0,
                "chapterTitle": "正在读取本地已缓存章节…",
            }));
            let mut loaded_cached = 0usize;
            for (step, &ci) in partition.cached_indices.iter().enumerate() {
                if cancel.is_cancelled() {
                    return Err(AppError::BadRequest(EXPORT_CANCELLED_MSG.to_string()).into());
                }
                let ch = &chapters[ci];
                match state
                    .book_service
                    .get_cached_content(user_ns, &book.book_url, &ch.url)
                    .await
                {
                    Ok(Some(c)) => {
                        results[ci] =
                            Some((ch.title.clone(), crate::export::html_to_plain_text(&c)));
                        loaded_cached += 1;
                    }
                    Ok(None) => {
                        skipped_uncached += 1;
                    }
                    Err(err) => {
                        failed_chapters += 1;
                        tracing::debug!(
                            "export cache-only read failed (ci={ci}, title={}): {err}",
                            ch.title
                        );
                    }
                }
                let _ = on_event.send(json!({
                    "event": "progress",
                    "bookIndex": book_index,
                    "bookName": book.name,
                    "done": step + 1,
                    "total": cached_total,
                    "stage": "content",
                    "cachedCount": loaded_cached,
                    "missingCount": skipped_uncached,
                    "downloadedCount": 0,
                    "failedChapters": failed_chapters,
                    "chapterTitle": ch.title,
                }));
            }
            cached_chapters = loaded_cached;
            if loaded_cached == 0 {
                return Err(AppError::BadRequest(
                    "本地已缓存章节为空，未写入空文件，请开启「导出前自动下载未缓存章节」后再试"
                        .to_string(),
                ).into());
            }
        }
        Fetcher::LocalTxt | Fetcher::LocalEpub => {
            let _ = on_event.send(json!({
                "event": "progress",
                "bookIndex": book_index,
                "bookName": book.name,
                "done": 0,
                "total": total,
                "stage": "content",
                "chapterTitle": "正在读取本地书籍章节…",
            }));
            let mut tasks: JoinSet<(usize, String, Result<String, AppError>)> = JoinSet::new();
            let mut next_ci = 0usize;
            let mut done = 0usize;

            while next_ci < chapters.len() || !tasks.is_empty() {
                if cancel.is_cancelled() {
                    tasks.abort_all();
                    return Err(AppError::BadRequest(EXPORT_CANCELLED_MSG.to_string()).into());
                }
                while tasks.len() < EXPORT_CONCURRENCY && next_ci < chapters.len() {
                    let ch = &chapters[next_ci];
                    let ci = next_ci;
                    let svc = state.clone();
                    let user_ns_owned = user_ns.to_string();
                    let ch_url = ch.url.clone();
                    let ch_title = ch.title.clone();
                    let fetcher_clone = fetcher.clone();
                    tasks.spawn(async move {
                        let content = match &fetcher_clone {
                            Fetcher::LocalTxt => {
                                svc.local_txt_book_service
                                    .get_content(&user_ns_owned, &ch_url)
                                    .await
                            }
                            Fetcher::LocalEpub => {
                                svc.local_epub_book_service
                                    .get_content(&user_ns_owned, &ch_url)
                                    .await
                            }
                            Fetcher::Online(_) | Fetcher::OnlineCacheOnly => unreachable!(),
                        };
                        (ci, ch_title, content)
                    });
                    next_ci += 1;
                }
                if tasks.is_empty() {
                    break;
                }
                let res = tokio::select! {
                    _ = cancel.wait_cancelled() => {
                        tasks.abort_all();
                        return Err(AppError::BadRequest(EXPORT_CANCELLED_MSG.to_string()).into());
                    }
                    joined = tasks.join_next() => match joined {
                        Some(Ok(r)) => r,
                        Some(Err(join_err)) => {
                            done += 1;
                            failed_chapters += 1;
                            tracing::warn!("export local chapter task join error: {join_err}");
                            continue;
                        }
                        None => break,
                    },
                };
                done += 1;
                let (ci, title, content_res) = res;
                let content = match content_res {
                    Ok(c) => crate::export::html_to_plain_text(&c),
                    Err(err) => {
                        if cancel.is_cancelled() {
                            tasks.abort_all();
                            return Err(AppError::BadRequest(EXPORT_CANCELLED_MSG.to_string()).into());
                        }
                        failed_chapters += 1;
                        tracing::debug!("export local chapter failed (ci={ci}, title={title}): {err}");
                        String::new()
                    }
                };
                results[ci] = Some((title.clone(), content));
                let _ = on_event.send(json!({
                    "event": "progress",
                    "bookIndex": book_index,
                    "bookName": book.name,
                    "done": done,
                    "total": total,
                    "stage": "content",
                    "failedChapters": failed_chapters,
                    "chapterTitle": title,
                }));
            }
            cached_chapters = total.saturating_sub(failed_chapters);
            if total > 0 && failed_chapters >= total {
                return Err(AppError::BadRequest(format!(
                    "全部 {total} 章正文读取失败，未写入空文件"
                )).into());
            }
        }
    }

    if cancel.is_cancelled() {
        return Err(AppError::BadRequest(EXPORT_CANCELLED_MSG.to_string()).into());
    }

    let collected: Vec<(String, String)> = if matches!(fetcher, Fetcher::OnlineCacheOnly) {
        results.into_iter().flatten().collect()
    } else {
        results
            .into_iter()
            .enumerate()
            .map(|(idx, slot)| {
                slot.unwrap_or_else(|| {
                    let fallback_title = chapters
                        .get(idx)
                        .map(|ch| ch.title.clone())
                        .unwrap_or_else(|| format!("第 {} 章", idx + 1));
                    (fallback_title, String::new())
                })
            })
            .collect()
    };

    let _ = on_event.send(json!({
        "event": "progress",
        "bookIndex": book_index,
        "bookName": book.name,
        "done": collected.len(),
        "total": collected.len(),
        "stage": "writing",
        "downloadedCount": downloaded_chapters,
        "failedChapters": failed_chapters,
        "chapterTitle": "正在写入导出文件…",
    }));

    // 3. 先写独占临时文件，再在取消互斥边界内原子发布到目标路径，杜绝半文件与取消后迟到成品。
    let ext = if format == "epub" { "epub" } else { "txt" };
    let chapter_count = collected.len();
    let sanitized_name = sanitize_file_name(&book.name);
    let tmp_path = folder.join(format!(".reader-export-{}.{ext}.tmp", uuid::Uuid::new_v4()));
    let mut tmp_guard = TempFileCleanupGuard::new(tmp_path.clone());

    match format {
        "epub" => {
            let title = book.name.clone();
            let author = book.author.trim().to_string();
            let path = tmp_path.clone();
            tokio::task::spawn_blocking(move || epub::write_epub(&title, &author, &collected, &path))
                .await
                .map_err(|e| AppError::Internal(e.into()))??;
        }
        _ => {
            let mut text = String::new();
            for (title, body) in &collected {
                text.push_str(title);
                text.push_str("\n\n");
                text.push_str(body);
                text.push_str("\n\n\n");
            }
            tokio::fs::write(&tmp_path, text)
                .await
                .map_err(|e| AppError::Internal(e.into()))?;
        }
    }

    if !cancel.try_begin_commit() {
        // 取消获胜：drop tmp_guard 自动删除临时文件，不发布正式成品。
        return Err(AppError::BadRequest(EXPORT_CANCELLED_MSG.to_string()).into());
    }

    let folder_owned = folder.to_path_buf();
    let tmp_for_publish = tmp_path.clone();
    let publish_res = tokio::task::spawn_blocking(move || {
        publish_export_file(&tmp_for_publish, &folder_owned, &sanitized_name, ext)
    })
    .await
    .map_err(|e| AppError::Internal(e.into()));
    cancel.finish_commit();

    let out_path = publish_res??;
    tmp_guard.disarm();

    Ok(ExportBookResult {
        path: out_path.to_string_lossy().to_string(),
        chapter_count,
        failed_chapters,
        downloaded_chapters,
        cached_chapters,
        skipped_uncached,
    })
}

/// 将已写完的临时文件不覆盖地发布到目标目录。
///
/// 优先使用 `fs::hard_link` + 删除临时文件：在 NTFS/ext4/APFS 上 `hard_link` 若目标已存在
/// 会由操作系统原子返回 `AlreadyExists`，绝对不会覆盖其他文件；若底层文件系统不支持硬链接，
/// 则在进程内锁保护下回退到 `!exists() + rename`。
fn publish_export_file(
    tmp_path: &Path,
    folder: &Path,
    sanitized_name: &str,
    ext: &str,
) -> Result<PathBuf, AppError> {
    let mut hard_link_supported = true;
    for attempt in 0..=9999usize {
        let candidate = if attempt == 0 {
            folder.join(format!("{sanitized_name}.{ext}"))
        } else {
            folder.join(format!("{sanitized_name} ({attempt}).{ext}"))
        };

        if hard_link_supported {
            match fs::hard_link(tmp_path, &candidate) {
                Ok(()) => {
                    let _ = fs::remove_file(tmp_path);
                    return Ok(candidate);
                }
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                    continue;
                }
                Err(_) => {
                    hard_link_supported = false;
                }
            }
        }

        let _guard = EXPORT_PUBLISH_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if candidate.exists() {
            continue;
        }
        fs::rename(tmp_path, &candidate).map_err(|e| AppError::Internal(e.into()))?;
        return Ok(candidate);
    }

    Err(AppError::BadRequest(
        "目标目录同名导出文件过多，无法分配新文件名".to_string(),
    ))
}

async fn resolve_chapters(
    state: &AppState,
    user_ns: &str,
    book: &Book,
    auto_download_missing: bool,
    cancel: &CancelSignal,
) -> Result<(Vec<BookChapter>, Fetcher), AppError> {
    let repaired_book_url = repair_encoded_url(&book.book_url);
    if is_local_pdf_origin(&book.origin) || is_local_pdf_url(&repaired_book_url) {
        return Err(AppError::BadRequest("PDF 暂不支持导出".to_string()));
    }
    if is_local_txt_origin(&book.origin) || is_local_txt_url(&repaired_book_url) {
        let chapters = state
            .local_txt_book_service
            .get_chapter_list(user_ns, &repaired_book_url)
            .await?;
        return Ok((chapters, Fetcher::LocalTxt));
    }
    if is_local_epub_origin(&book.origin) || is_local_epub_url(&repaired_book_url) {
        let chapters = state
            .local_epub_book_service
            .get_chapter_list(user_ns, &repaired_book_url)
            .await?;
        return Ok((chapters, Fetcher::LocalEpub));
    }

    // 纯缓存模式优先从本地缓存清单解析目录：即使离线或原书源已删除，也能直接导出本地已缓存章节。
    if !auto_download_missing {
        if let Ok(Some(manifest)) = state
            .book_service
            .load_cache_manifest(user_ns, &book.book_url)
            .await
        {
            if !manifest.chapters.is_empty() {
                let chapters: Vec<BookChapter> = manifest
                    .chapters
                    .into_iter()
                    .map(|entry| BookChapter {
                        title: entry.title,
                        url: entry.url,
                        index: entry.index,
                        is_volume: entry.is_volume,
                        ..Default::default()
                    })
                    .collect();
                return Ok((chapters, Fetcher::OnlineCacheOnly));
            }
        }
    }

    // 与阅读页 `book.rs::get_chapter_list_core` 统一书源与目录地址解析口径：
    // 1) 忽略书源 URL 尾斜杠差异；2) `toc_url` 为空时先补拉详情取真实目录地址；3) 统一 `repair_encoded_url`。
    let origin_opt = normalized_url_arg(Some(book.origin.as_str()));
    let book_url_opt = normalized_url_arg(Some(book.book_url.as_str()));
    let toc_url_opt = normalized_url_arg(book.toc_url.as_deref());

    let source = resolve_book_source(
        state,
        user_ns,
        origin_opt,
        None,
        book_url_opt.as_deref().or(toc_url_opt.as_deref()),
    )
    .await
    .map_err(|err| match err {
        AppError::NotFound(_) => AppError::BadRequest(format!("书源不存在: {}", book.origin)),
        other => other,
    })?;

    let toc_url = if let Some(u) = toc_url_opt {
        u
    } else if let Some(b_url) = book_url_opt {
        let detail = state
            .book_service
            .get_book_info(user_ns, &source, &b_url)
            .await?;
        repair_encoded_url(
            detail
                .toc_url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&b_url),
        )
    } else {
        return Err(AppError::BadRequest("书籍缺少有效的目录或详情地址".to_string()));
    };

    let chapters = state
        .book_service
        .get_chapter_list_cancellable(user_ns, &source, &toc_url, Some(cancel))
        .await?;
    if !auto_download_missing {
        return Ok((chapters, Fetcher::OnlineCacheOnly));
    }
    Ok((chapters, Fetcher::Online(Arc::new(source))))
}

/// Parse 1-based chapter expressions such as `1-20,25,30-35`.
fn parse_chapter_ranges(input: &str, total: usize) -> Result<Vec<usize>, String> {
    let mut indices = Vec::new();
    for part in input.split(&[',', '，', ' '][..]) {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let parse_number = |value: &str| -> Result<usize, String> {
            let number = value
                .parse::<usize>()
                .map_err(|_| format!("章节序号无效: {value}"))?;
            if number == 0 || number > total {
                Err(format!("章节序号超出范围: {number}"))
            } else {
                Ok(number - 1)
            }
        };
        if let Some((start, end)) = part.split_once(&['-', '~'][..]) {
            let start = parse_number(start.trim())?;
            let end = if end.trim().is_empty() {
                total.saturating_sub(1)
            } else {
                parse_number(end.trim())?
            };
            if start > end {
                return Err(format!("章节区间无效: {part}"));
            }
            indices.extend(start..=end);
        } else {
            let index = parse_number(part)?;
            indices.push(index);
        }
    }
    indices.sort_unstable();
    indices.dedup();
    Ok(indices)
}

/// 清洗文件名非法字符 (Windows / 通用)。
fn sanitize_file_name(name: &str) -> String {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return "未命名".to_string();
    }
    let mut out = String::with_capacity(trimmed.len());
    for ch in trimmed.chars() {
        if matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
            out.push('_');
        } else {
            out.push(ch);
        }
    }
    out
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProbeExportSourceRequest {
    pub book_url: String,
    pub book_source_url: String,
    #[serde(default)]
    pub sample_count: Option<usize>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ProbeExportSourceResult {
    pub reachable: bool,
    pub chapter_count: usize,
    pub sampled_count: usize,
    pub passed_count: usize,
    pub first_chapter_title: Option<String>,
    pub last_chapter_title: Option<String>,
    pub latency_ms: u64,
    pub sample_chars: usize,
    pub reason: Option<String>,
}

/// 挑选候选源正文抽检索引：优先首章 + 中段章（sample_count=3 时再补末章），自动去重保序。
fn pick_probe_chapter_indices(total: usize, sample_count: usize) -> Vec<usize> {
    if total == 0 || sample_count == 0 {
        return Vec::new();
    }
    let capped = sample_count.clamp(1, 3);
    let mut picks = vec![0usize];
    if capped >= 2 && total > 1 {
        let mid = total / 2;
        if !picks.contains(&mid) {
            picks.push(mid);
        }
    }
    if capped >= 3 && total > 2 {
        let last = total - 1;
        if !picks.contains(&last) {
            picks.push(last);
        }
    }
    picks
}

/// 校验抽检正文是否有效，拦截空正文、超短占位以及短文本形态的登录/VIP/防盗页。
fn classify_probed_chapter_text(plain: &str) -> Result<usize, String> {
    let visible_chars = plain.chars().filter(|c| !c.is_whitespace()).count();
    if visible_chars == 0 {
        return Err("正文为空".to_string());
    }
    let lower = plain.to_ascii_lowercase();
    const BLOCK_HINTS: &[&str] = &[
        "请先登录",
        "登录后阅读",
        "登录后查看",
        "请订阅本章节",
        "购买vip",
        "购买本章节",
        "正在手打中，请稍等片刻",
        "内容更新后，请重新刷新页面",
        "访问过于频繁",
        "请求过于频繁",
        "just a moment",
        "access denied",
    ];
    if visible_chars < 300 && BLOCK_HINTS.iter().any(|hint| lower.contains(hint)) {
        return Err("疑似登录/VIP/防盗占位页".to_string());
    }
    if visible_chars < PROBE_MIN_VALID_CHARS {
        return Err(format!("正文过短（仅 {visible_chars} 字，疑似占位或规则失效）"));
    }
    Ok(visible_chars)
}

fn probe_failed_result(started: Instant, reason: String) -> ApiResponse<ProbeExportSourceResult> {
    ApiResponse::ok(ProbeExportSourceResult {
        reachable: false,
        chapter_count: 0,
        sampled_count: 0,
        passed_count: 0,
        first_chapter_title: None,
        last_chapter_title: None,
        latency_ms: started.elapsed().as_millis() as u64,
        sample_chars: 0,
        reason: Some(reason),
    })
}

/// 导出换源前的只读候选源探活命令：
/// - 仅拉取候选详情、纯内存目录并串行抽检 1~2 章正文（严格 reject_non_2xx 且不写盘）；
/// - 绝不改动书架绑定、绝不读写或污染任何本地缓存目录。
#[tauri::command]
pub async fn probe_export_source_candidate(
    state: tauri::State<'_, AppState>,
    req: ProbeExportSourceRequest,
) -> Result<ApiResponse<ProbeExportSourceResult>, AppError> {
    let started = Instant::now();
    let user_ns = "default";
    let Some(book_url) = normalized_url_arg(Some(req.book_url.as_str())) else {
        return Err(AppError::BadRequest("候选书籍地址不能为空".to_string()));
    };
    let Some(source_url) = normalized_url_arg(Some(req.book_source_url.as_str())) else {
        return Err(AppError::BadRequest("候选书源地址不能为空".to_string()));
    };

    let source = match resolve_book_source(
        state.inner(),
        user_ns,
        Some(source_url),
        None,
        Some(&book_url),
    )
    .await
    {
        Ok(src) => src,
        Err(err) => {
            return Ok(probe_failed_result(
                started,
                clean_export_error_message(&err),
            ));
        }
    };

    let toc_url = match tokio::time::timeout(
        PROBE_TOC_TIMEOUT,
        state
            .book_service
            .get_book_info(user_ns, &source, &book_url),
    )
    .await
    {
        Ok(Ok(detail)) => repair_encoded_url(
            detail
                .toc_url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&book_url),
        ),
        Ok(Err(err)) => {
            return Ok(probe_failed_result(
                started,
                format!("详情解析失败：{}", clean_export_error_message(&err)),
            ));
        }
        Err(_) => {
            return Ok(probe_failed_result(
                started,
                format!("获取详情超时（>{}s）", PROBE_TOC_TIMEOUT.as_secs()),
            ));
        }
    };

    let chapters = match tokio::time::timeout(
        PROBE_TOC_TIMEOUT,
        state
            .book_service
            .probe_chapter_list_ephemeral(user_ns, &source, &toc_url, None),
    )
    .await
    {
        Ok(Ok(list)) => list,
        Ok(Err(err)) => {
            return Ok(probe_failed_result(
                started,
                format!("目录解析失败：{}", clean_export_error_message(&err)),
            ));
        }
        Err(_) => {
            return Ok(probe_failed_result(
                started,
                format!("目录拉取超时（>{}s）", PROBE_TOC_TIMEOUT.as_secs()),
            ));
        }
    };

    let content_chapters: Vec<&BookChapter> = chapters
        .iter()
        .filter(|ch| !ch.is_volume && !ch.url.trim().is_empty())
        .collect();
    if content_chapters.is_empty() {
        return Ok(probe_failed_result(
            started,
            "目录为空或无有效正文章节".to_string(),
        ));
    }

    let first_chapter_title = content_chapters.first().map(|ch| ch.title.clone());
    let last_chapter_title = content_chapters.last().map(|ch| ch.title.clone());
    let sample_limit = req.sample_count.unwrap_or(2).clamp(1, 3);
    let sample_indices = pick_probe_chapter_indices(content_chapters.len(), sample_limit);

    let mut sampled_count = 0usize;
    let mut passed_count = 0usize;
    let mut sample_chars = 0usize;
    let mut first_failure: Option<String> = None;

    for idx in sample_indices {
        let ch = content_chapters[idx];
        sampled_count += 1;
        let fetch_res = tokio::time::timeout(
            PROBE_CHAPTER_TIMEOUT,
            state.book_service.probe_content_strict_ephemeral(
                user_ns,
                &book_url,
                &source,
                &ch.url,
                Some(&ch.title),
                None,
            ),
        )
        .await;

        match fetch_res {
            Ok(Ok(raw)) => {
                let plain = crate::export::html_to_plain_text(&raw);
                match classify_probed_chapter_text(&plain) {
                    Ok(chars) => {
                        passed_count += 1;
                        sample_chars = sample_chars.saturating_add(chars);
                    }
                    Err(reason) => {
                        if first_failure.is_none() {
                            first_failure = Some(reason);
                        }
                    }
                }
            }
            Ok(Err(err)) => {
                let kind = classify_cache_error(&err);
                let msg = clean_export_error_message(&err);
                if first_failure.is_none() {
                    first_failure = Some(msg);
                }
                // 遇 429 限流或 401/403 立即短路，避免对限流站继续补发抽检请求。
                if matches!(
                    kind,
                    CacheFailureKind::RateLimited { .. } | CacheFailureKind::AuthRequired
                ) {
                    break;
                }
            }
            Err(_) => {
                if first_failure.is_none() {
                    first_failure = Some(format!(
                        "正文抽检超时（>{}s）",
                        PROBE_CHAPTER_TIMEOUT.as_secs()
                    ));
                }
                break;
            }
        }
    }

    let reachable = sampled_count > 0 && passed_count == sampled_count;
    Ok(ApiResponse::ok(ProbeExportSourceResult {
        reachable,
        chapter_count: content_chapters.len(),
        sampled_count,
        passed_count,
        first_chapter_title,
        last_chapter_title,
        latency_ms: started.elapsed().as_millis() as u64,
        sample_chars,
        reason: if reachable { None } else { first_failure },
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;

    #[test]
    fn parses_chapter_ranges_with_dedup_and_bounds() {
        assert_eq!(
            parse_chapter_ranges("1-3, 2，5~6, 6-", 6).unwrap(),
            vec![0, 1, 2, 4, 5]
        );
        assert!(parse_chapter_ranges("0", 6).is_err());
        assert!(parse_chapter_ranges("7", 6).is_err());
        assert!(parse_chapter_ranges("3-1", 6).is_err());
        assert!(parse_chapter_ranges("abc", 6).is_err());
    }

    #[test]
    fn export_request_deserializes_with_and_without_optional_folder_and_task_id() {
        let legacy: ExportBooksRequest = serde_json::from_value(json!({
            "books": [],
            "format": "txt",
            "chapterRanges": {}
        }))
        .expect("legacy payload should deserialize");
        assert!(legacy.folder.is_none());
        assert!(legacy.task_id.is_none());
        assert!(legacy.auto_download_missing);

        let modern: ExportBooksRequest = serde_json::from_value(json!({
            "books": [],
            "format": "epub",
            "chapterRanges": { "u1": "1-10" },
            "folder": "C:/exports",
            "taskId": "export-123",
            "autoDownloadMissing": false
        }))
        .expect("modern payload should deserialize");
        assert_eq!(modern.folder.as_deref(), Some("C:/exports"));
        assert_eq!(modern.task_id.as_deref(), Some("export-123"));
        assert!(!modern.auto_download_missing);
    }

    #[test]
    fn partitions_chapters_into_volume_cached_and_missing() {
        let chapters = vec![
            BookChapter {
                title: "第一卷".to_string(),
                url: "vol-1".to_string(),
                index: 0,
                is_volume: true,
                ..Default::default()
            },
            BookChapter {
                title: "第1章".to_string(),
                url: "https://example.com/1".to_string(),
                index: 1,
                ..Default::default()
            },
            BookChapter {
                title: "第2章".to_string(),
                url: "https://example.com/2".to_string(),
                index: 2,
                ..Default::default()
            },
        ];
        let cached: HashSet<String> = ["https://example.com/1".to_string()].into_iter().collect();
        let part = partition_chapter_indices(&chapters, &cached);
        assert_eq!(part.volume_indices, vec![0]);
        assert_eq!(part.cached_indices, vec![1]);
        assert_eq!(part.missing_indices, vec![2]);
    }

    #[test]
    fn groups_duplicate_missing_urls_preserving_order_and_all_indices() {
        let chapters = vec![
            BookChapter {
                title: "第1章".to_string(),
                url: "https://example.com/1".to_string(),
                index: 0,
                ..Default::default()
            },
            BookChapter {
                title: "第2章".to_string(),
                url: "https://example.com/2".to_string(),
                index: 1,
                ..Default::default()
            },
            BookChapter {
                title: "第1章（重复链接）".to_string(),
                url: "https://example.com/1".to_string(),
                index: 2,
                ..Default::default()
            },
        ];
        let groups = group_indices_by_url(&chapters, &[0, 1, 2]);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].url, "https://example.com/1");
        assert_eq!(groups[0].indices, vec![0, 2]);
        assert_eq!(groups[1].url, "https://example.com/2");
        assert_eq!(groups[1].indices, vec![1]);
    }

    #[test]
    fn retry_policy_retries_partial_failures_and_small_batches_only() {
        assert!(!should_retry_failed_chapters(0, 100));
        assert!(!should_retry_failed_chapters(0, 0));
        assert!(should_retry_failed_chapters(5, 100));
        assert!(should_retry_failed_chapters(10, 10));
        assert!(should_retry_failed_chapters(30, 30));
        assert!(!should_retry_failed_chapters(31, 31));
        assert!(!should_retry_failed_chapters(500, 500));
    }

    #[test]
    fn validate_export_folder_accepts_existing_dir_and_rejects_missing_or_blank() {
        let tmp = std::env::temp_dir();
        assert_eq!(
            validate_export_folder(tmp.to_string_lossy().as_ref()).unwrap(),
            tmp
        );
        assert!(validate_export_folder("   ").is_err());
        let missing = tmp.join(format!("reader_nonexistent_dir_{}", uuid::Uuid::new_v4()));
        assert!(validate_export_folder(missing.to_string_lossy().as_ref()).is_err());
    }

    #[test]
    fn export_cancellation_guard_cancels_running_and_early_requests() {
        let running_id = format!("test-export-running-{}", uuid::Uuid::new_v4());
        {
            let guard = ExportCancellationGuard::register(Some(&running_id));
            assert!(!guard.is_cancelled());
            assert!(request_export_cancel(&running_id));
            assert!(guard.is_cancelled());
        }
        assert!(!EXPORT_REGISTRY
            .lock()
            .unwrap()
            .active
            .contains_key(&running_id));

        let early_id = format!("test-export-early-{}", uuid::Uuid::new_v4());
        assert!(!request_export_cancel(&early_id));
        {
            let guard = ExportCancellationGuard::register(Some(&early_id));
            assert!(guard.is_cancelled());
        }
        assert!(!EXPORT_REGISTRY
            .lock()
            .unwrap()
            .early_cancels
            .contains_key(&early_id));
    }

    /// 回归测试：单锁注册表在并发交错（register ∥ request_export_cancel）下绝不会丢取消。
    #[test]
    fn export_registry_concurrent_register_and_cancel_never_drops_cancellation() {
        for round in 0..200 {
            let task_id = format!("test-race-{round}-{}", uuid::Uuid::new_v4());
            let barrier = Arc::new(Barrier::new(2));

            let b1 = Arc::clone(&barrier);
            let id1 = task_id.clone();
            let cancel_thread = std::thread::spawn(move || {
                b1.wait();
                request_export_cancel(&id1)
            });

            let b2 = Arc::clone(&barrier);
            let id2 = task_id.clone();
            let reg_thread = std::thread::spawn(move || {
                b2.wait();
                let guard = ExportCancellationGuard::register(Some(&id2));
                // 等待取消线程结束前先拿 token，再验证无论谁先抢到锁，token 最终必为已取消。
                let token = guard.token();
                (guard, token)
            });

            let _ = cancel_thread.join().expect("cancel thread panicked");
            let (guard, token) = reg_thread.join().expect("register thread panicked");
            assert!(
                token.is_cancelled(),
                "round {round}: concurrent cancel and register dropped cancellation!"
            );
            drop(guard);
        }
    }

    #[test]
    fn export_commit_gate_mutually_excludes_cancel_and_publish() {
        let cancelled_first = ExportCancelToken::new();
        assert!(cancelled_first.cancel());
        assert!(!cancelled_first.try_begin_commit());

        let commit_first = ExportCancelToken::new();
        assert!(commit_first.try_begin_commit());
        // 提交进行中到达的取消：当前书继续完成，但置位 cancelled 供后续书立刻停止。
        assert!(!commit_first.cancel());
        assert!(commit_first.is_cancelled());
        commit_first.finish_commit();
        assert!(!commit_first.try_begin_commit());
    }

    #[test]
    fn publish_export_file_is_no_clobber_and_temp_guard_cleans_up() {
        let dir = std::env::temp_dir().join(format!("reader_export_pub_{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();

        let tmp1 = dir.join(".tmp1");
        fs::write(&tmp1, "book-v1").unwrap();
        let out1 = publish_export_file(&tmp1, &dir, "天才俱乐部", "txt").unwrap();
        assert_eq!(out1, dir.join("天才俱乐部.txt"));
        assert!(!tmp1.exists());
        assert_eq!(fs::read_to_string(&out1).unwrap(), "book-v1");

        let tmp2 = dir.join(".tmp2");
        fs::write(&tmp2, "book-v2").unwrap();
        let out2 = publish_export_file(&tmp2, &dir, "天才俱乐部", "txt").unwrap();
        assert_eq!(out2, dir.join("天才俱乐部 (1).txt"));
        assert!(!tmp2.exists());
        assert_eq!(fs::read_to_string(&out1).unwrap(), "book-v1");
        assert_eq!(fs::read_to_string(&out2).unwrap(), "book-v2");

        // 模拟取消时自动删除临时文件。
        let tmp_cancelled = dir.join(".tmp_cancel");
        fs::write(&tmp_cancelled, "should-be-removed").unwrap();
        {
            let _guard = TempFileCleanupGuard::new(tmp_cancelled.clone());
            assert!(tmp_cancelled.exists());
        }
        assert!(!tmp_cancelled.exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn export_cancel_token_wakes_waiter_promptly() {
        let token = Arc::new(ExportCancelToken::new());
        let waiter = token.clone();
        let handle = tokio::spawn(async move {
            waiter.wait_cancelled().await;
        });
        tokio::task::yield_now().await;
        token.cancel();
        tokio::time::timeout(Duration::from_secs(1), handle)
            .await
            .expect("cancel waiter should wake promptly")
            .expect("waiter task should succeed");
    }

    #[test]
    fn export_breaker_trips_on_parse_failures_429_and_404_streak_and_ignores_cancelled() {
        // 1) 连续 5 次解析失败触发熔断
        let mut parse_breaker = CacheCircuitBreaker::default();
        for i in 0..4 {
            let step = step_export_breaker(
                &mut parse_breaker,
                &Err(AppError::BadRequest("书源正文解析为空，请检查正文规则".to_string())),
            );
            assert!(matches!(step, ExportBreakerStep::Failure { trip: None, .. }), "iter {i}");
        }
        let trip = step_export_breaker(
            &mut parse_breaker,
            &Err(AppError::BadRequest("书源正文解析为空，请检查正文规则".to_string())),
        );
        assert!(matches!(
            trip,
            ExportBreakerStep::Failure {
                trip: Some(ExportCircuitStop {
                    stop_reason: CacheStopReason::CircuitOpen,
                    ..
                }),
                ..
            }
        ));

        // 2) HTTP 429 立即熔断
        let mut rate_breaker = CacheCircuitBreaker::default();
        let rate_trip = step_export_breaker(
            &mut rate_breaker,
            &Err(AppError::BadRequest("HTTP 429 (Retry-After: 10)".to_string())),
        );
        assert!(matches!(
            rate_trip,
            ExportBreakerStep::Failure {
                trip: Some(ExportCircuitStop {
                    stop_reason: CacheStopReason::CircuitOpen,
                    ..
                }),
                ..
            }
        ));

        // 3) 连续 10 章 404 触发软暂停
        let mut not_found_breaker = CacheCircuitBreaker::default();
        for _ in 0..9 {
            let step = step_export_breaker(&mut not_found_breaker, &Err(AppError::BadRequest("HTTP 404".to_string())));
            assert!(matches!(step, ExportBreakerStep::Failure { trip: None, .. }));
        }
        let nf_trip = step_export_breaker(&mut not_found_breaker, &Err(AppError::BadRequest("HTTP 404".to_string())));
        assert!(matches!(
            nf_trip,
            ExportBreakerStep::Failure {
                trip: Some(ExportCircuitStop {
                    stop_reason: CacheStopReason::CircuitOpen,
                    ..
                }),
                ..
            }
        ));

        // 4) 本地 IO 错误归类为 LocalError（不误导换源）
        let mut io_breaker = CacheCircuitBreaker::default();
        let io_trip = step_export_breaker(
            &mut io_breaker,
            &Err(AppError::Internal(anyhow::anyhow!("写入本地缓存失败: no space left"))),
        );
        assert!(matches!(
            io_trip,
            ExportBreakerStep::Failure {
                trip: Some(ExportCircuitStop {
                    stop_reason: CacheStopReason::LocalError,
                    ..
                }),
                ..
            }
        ));

        // 5) 取消错误不触发熔断
        let cancelled = step_export_breaker(
            &mut not_found_breaker,
            &Err(AppError::Internal(anyhow::anyhow!(CANCELLED_ERR))),
        );
        assert_eq!(cancelled, ExportBreakerStep::Cancelled);

        // 6) 书级外部取消（即使非用户 ExportCancelToken）绝不退化为正常完成，内部熔断优先保留熔断原因
        assert!(should_abort_batch_as_cancelled(false, true, &None, true));
        assert!(should_abort_batch_as_cancelled(false, false, &None, true));
        assert!(!should_abort_batch_as_cancelled(
            false,
            false,
            &Some(ExportCircuitStop {
                stop_reason: CacheStopReason::CircuitOpen,
                circuit_reason: "检测到书源限流".to_string(),
            }),
            true
        ));

        // 7) pass2 中途熔断时保留 pass1 未重试到的失败记录
        let g1 = UniqueChapterGroup {
            url: "u1".into(),
            title: "c1".into(),
            indices: vec![0],
        };
        let g2 = UniqueChapterGroup {
            url: "u2".into(),
            title: "c2".into(),
            indices: vec![1],
        };
        let merged = merge_retry_failed_groups(
            vec![(g1.clone(), "err1".into()), (g2.clone(), "err2".into())],
            &["u1".to_string()],
            vec![],
        );
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].0.url, "u2");
    }

    #[test]
    fn build_book_failed_payload_emits_structured_stop_reason_and_cleans_prefix() {
        let book = Book {
            book_url: "https://src-a.example/book/1".to_string(),
            origin: "https://src-a.example".to_string(),
            name: "天才俱乐部".to_string(),
            ..Default::default()
        };

        let circuit_err = ExportOneError::CircuitOpen {
            stop_reason: CacheStopReason::CircuitOpen,
            circuit_reason: "检测到书源限流 (HTTP 429)，已自动停止".to_string(),
            cached_chapters: 51,
            message: "导出自动下载已熔断停止：检测到书源限流 (HTTP 429)，已自动停止。已保留本地 51 章缓存未丢失".to_string(),
        };
        let payload = build_book_failed_payload(0, &book, &circuit_err);
        assert_eq!(payload["event"], "book_failed");
        assert_eq!(payload["bookUrl"], "https://src-a.example/book/1");
        assert_eq!(payload["origin"], "https://src-a.example");
        assert_eq!(payload["stopReason"], "circuit_open");
        assert_eq!(payload["cachedChapters"], 51);
        assert!(!payload["error"].as_str().unwrap().starts_with("bad request:"));

        // 拉目录阶段遭遇 429 也会带出结构化 circuit_open，且去掉 bad request 前缀
        let toc_429 = ExportOneError::Other(AppError::BadRequest("HTTP 429".to_string()));
        let toc_payload = build_book_failed_payload(1, &book, &toc_429);
        assert_eq!(toc_payload["stopReason"], "circuit_open");
        assert_eq!(toc_payload["error"], "HTTP 429");

        // 普通错误不误标为熔断
        let plain_err = ExportOneError::Other(AppError::BadRequest("该书无章节, 无法导出".to_string()));
        let plain_payload = build_book_failed_payload(2, &book, &plain_err);
        assert!(plain_payload["stopReason"].is_null());
        assert_eq!(plain_payload["error"], "该书无章节, 无法导出");
    }

    #[test]
    fn probe_helpers_pick_indices_and_reject_placeholder_content() {
        assert_eq!(pick_probe_chapter_indices(0, 2), Vec::<usize>::new());
        assert_eq!(pick_probe_chapter_indices(1, 2), vec![0]);
        assert_eq!(pick_probe_chapter_indices(582, 2), vec![0, 291]);
        assert_eq!(pick_probe_chapter_indices(582, 3), vec![0, 291, 581]);

        assert!(classify_probed_chapter_text("   \n\t ").is_err());
        assert!(classify_probed_chapter_text("太短了").is_err());
        let login_gate = "请先登录后阅读完整章节，否则无法继续观看。".repeat(3);
        assert!(classify_probed_chapter_text(&login_gate).is_err());

        let normal_body = "林弦推开实验室的大门，屏幕上跳动着奇异的倒计时数字。".repeat(8);
        let chars = classify_probed_chapter_text(&normal_body).expect("normal text should pass");
        assert!(chars >= PROBE_MIN_VALID_CHARS);
    }
}
