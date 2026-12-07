//! 批量导出书架书籍为 txt / epub。进度通过 IPC Channel 逐章推送。

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use once_cell::sync::Lazy;
use serde::Deserialize;
use serde_json::{json, Value};
use tauri::ipc::Channel;
use tauri::Manager;
use tauri_plugin_dialog::DialogExt;
use tokio::sync::{oneshot, Notify};
use tokio::task::JoinSet;

use crate::api::commands::book::{normalized_url_arg, resolve_book_source};
use crate::api::commands::window::reapply_window_opacity;
use crate::api::AppState;
use crate::app::window_state::WindowStateStore;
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

/// 打开原生目录选择框期间临时解除窗口置顶，避免全屏置顶态（`WS_EX_TOPMOST`）把目录框盖住；
/// 无论选定目录、取消、出错还是异常展开，离开作用域时都无条件按窗口模式恢复置顶与透明度。
struct TopmostRestoreGuard {
    window: tauri::WebviewWindow,
    app: tauri::AppHandle,
    was_topmost: bool,
}

impl TopmostRestoreGuard {
    fn suspend_if_needed(window: tauri::WebviewWindow, app: tauri::AppHandle) -> Self {
        let was_topmost = app
            .try_state::<Mutex<WindowStateStore>>()
            .and_then(|store| store.inner().lock().ok().and_then(|g| g.load()))
            .map(|state| state.mini_mode)
            .unwrap_or(false);
        if was_topmost {
            let _ = window.set_always_on_top(false);
            reapply_window_opacity(&window);
        }
        Self {
            window,
            app,
            was_topmost,
        }
    }
}

impl Drop for TopmostRestoreGuard {
    fn drop(&mut self) {
        if !self.was_topmost {
            return;
        }
        let should_restore = self
            .app
            .try_state::<Mutex<WindowStateStore>>()
            .and_then(|store| store.inner().lock().ok().and_then(|g| g.load()))
            .map(|state| state.mini_mode)
            .unwrap_or(true);
        if should_restore {
            let _ = self.window.set_always_on_top(true);
            reapply_window_opacity(&self.window);
        }
        let _ = self.window.set_focus();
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

/// 章节内容的获取方式: 本地书直接读文件, 在线书带 BookSource 走抓取+缓存。
#[derive(Clone)]
enum Fetcher {
    LocalTxt,
    LocalEpub,
    Online(crate::model::book_source::BookSource),
}

struct ExportBookResult {
    path: String,
    chapter_count: usize,
    failed_chapters: usize,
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
    let on_event_clone = on_event.clone();
    let cancel_token = cancel_guard.token();
    tokio::spawn(async move {
        let _cancel_guard = cancel_guard;
        let mut completion_guard = ExportTaskCompletionGuard::new(on_event_clone.clone());
        let total = books.len();
        let mut succeeded = 0usize;
        let mut failed = 0usize;
        let mut failed_chapters_total = 0usize;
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
                &on_event_clone,
                book_index,
                &cancel_token,
            )
            .await
            {
                Ok(res) => {
                    succeeded += 1;
                    failed_chapters_total += res.failed_chapters;
                    let _ = on_event_clone.send(json!({
                        "event": "book_done",
                        "bookIndex": book_index,
                        "bookName": book_name,
                        "path": res.path,
                        "chapters": res.chapter_count,
                        "failedChapters": res.failed_chapters,
                    }));
                }
                Err(err) => {
                    let msg = err.to_string();
                    // 用户取消静默退出, 其它失败逐书可见。
                    let is_cancel = cancel_token.is_cancelled()
                        || msg.contains(EXPORT_CANCELLED_MSG)
                        || msg.contains(CANCELLED_ERR)
                        || msg.contains("操作已取消");
                    if is_cancel {
                        cancelled = true;
                        break;
                    }
                    failed += 1;
                    let _ = on_event_clone.send(json!({
                        "event": "book_failed",
                        "bookIndex": book_index,
                        "bookName": book_name,
                        "error": msg,
                        "cancelled": false,
                    }));
                }
            }
        }
        let _ = on_event_clone.send(json!({
            "event": "end",
            "total": total,
            "succeeded": succeeded,
            "failed": failed,
            "failedChapters": failed_chapters_total,
            "folder": folder.to_string_lossy(),
            "cancelled": cancelled,
        }));
        completion_guard.mark_completed();
    });
    Ok(())
}

async fn export_one(
    state: &AppState,
    user_ns: &str,
    book: &Book,
    chapter_range: &str,
    format: &str,
    folder: &Path,
    on_event: &Channel<Value>,
    book_index: usize,
    cancel: &ExportCancelToken,
) -> Result<ExportBookResult, AppError> {
    if cancel.is_cancelled() {
        return Err(AppError::BadRequest(EXPORT_CANCELLED_MSG.to_string()));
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

    // 1. 解析章节目录与内容获取方式（支持中途取消立刻唤醒 + 超时兜底）。
    let (chapters, fetcher) = tokio::select! {
        _ = cancel.wait_cancelled() => {
            return Err(AppError::BadRequest(EXPORT_CANCELLED_MSG.to_string()));
        }
        res = tokio::time::timeout(
            EXPORT_TOC_TIMEOUT,
            resolve_chapters(state, user_ns, book, &cancel_signal),
        ) => {
            match res {
                Ok(inner) => inner?,
                Err(_) => {
                    return Err(AppError::BadRequest(format!(
                        "解析目录超时（超过 {} 秒），请检查书源或网络后重试",
                        EXPORT_TOC_TIMEOUT.as_secs()
                    )));
                }
            }
        }
    };
    if cancel.is_cancelled() {
        return Err(AppError::BadRequest(EXPORT_CANCELLED_MSG.to_string()));
    }

    let chapters = if chapter_range.trim().is_empty() {
        chapters
    } else {
        let indices = parse_chapter_ranges(chapter_range, chapters.len())
            .map_err(AppError::BadRequest)?;
        if indices.is_empty() {
            return Err(AppError::BadRequest("自定义章节为空".to_string()));
        }
        indices
            .into_iter()
            .filter_map(|index| chapters.get(index).cloned())
            .collect()
    };
    if chapters.is_empty() {
        return Err(AppError::BadRequest("该书无章节, 无法导出".to_string()));
    }

    // 目录就绪后立刻推送首帧总章数，明确通知前端已过目录阶段。
    const EXPORT_CONCURRENCY: usize = 16;
    let total = chapters.len();
    let _ = on_event.send(json!({
        "event": "progress",
        "bookIndex": book_index,
        "bookName": book.name,
        "done": 0,
        "total": total,
        "stage": "content",
        "chapterTitle": "正在抓取章节正文…",
    }));

    // 2. 并发拉取正文 (spawn-join 交错, JoinSet 限并发度); get_content 自带缓存,
    //    命中即返回。进度在 join 步发单调递增的 done 计数, 避免乱序完成导致进度条回跳。
    let mut results: Vec<Option<(String, String)>> = vec![None; total];
    let mut tasks: JoinSet<(usize, String, Result<String, AppError>)> = JoinSet::new();
    let mut next_ci = 0usize;
    let mut done = 0usize;
    let mut failed_chapters = 0usize;

    while next_ci < chapters.len() || !tasks.is_empty() {
        if cancel.is_cancelled() {
            tasks.abort_all();
            return Err(AppError::BadRequest(EXPORT_CANCELLED_MSG.to_string()));
        }
        // 派发新任务, 直到达到并发上限或章节用完。
        while tasks.len() < EXPORT_CONCURRENCY && next_ci < chapters.len() {
            let ch = &chapters[next_ci];
            let ci = next_ci;
            let svc = state.clone();
            let user_ns_owned = user_ns.to_string();
            let book_url_owned = book.book_url.clone();
            let ch_url = ch.url.clone();
            let ch_title = ch.title.clone();
            let fetcher_clone = fetcher.clone();
            let chapter_cancel = cancel_signal.clone();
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
                    Fetcher::Online(source) => {
                        match tokio::time::timeout(
                            EXPORT_CHAPTER_TIMEOUT,
                            svc.book_service.get_content_cancellable(
                                &user_ns_owned,
                                &book_url_owned,
                                source,
                                &ch_url,
                                Some(&chapter_cancel),
                            ),
                        )
                        .await
                        {
                            Ok(res) => res,
                            Err(_) => Err(AppError::BadRequest(format!(
                                "章节抓取超时（{} 秒）",
                                EXPORT_CHAPTER_TIMEOUT.as_secs()
                            ))),
                        }
                    }
                };
                (ci, ch_title, content)
            });
            next_ci += 1;
        }
        if tasks.is_empty() {
            break;
        }
        // 等一个完成或收到取消信号立刻中止剩余在途任务。
        let res = tokio::select! {
            _ = cancel.wait_cancelled() => {
                tasks.abort_all();
                return Err(AppError::BadRequest(EXPORT_CANCELLED_MSG.to_string()));
            }
            joined = tasks.join_next() => match joined {
                Some(Ok(r)) => r,
                Some(Err(join_err)) => {
                    done += 1;
                    failed_chapters += 1;
                    tracing::warn!("export chapter task join error: {join_err}");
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
                    return Err(AppError::BadRequest(EXPORT_CANCELLED_MSG.to_string()));
                }
                failed_chapters += 1;
                tracing::debug!("export chapter failed (ci={ci}, title={title}): {err}");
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

    if cancel.is_cancelled() {
        return Err(AppError::BadRequest(EXPORT_CANCELLED_MSG.to_string()));
    }

    if total > 0 && failed_chapters >= total {
        return Err(AppError::BadRequest(format!(
            "全部 {total} 章正文抓取失败，未写入空文件，请检查书源或网络"
        )));
    }

    let collected: Vec<(String, String)> = results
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
        .collect();

    let _ = on_event.send(json!({
        "event": "progress",
        "bookIndex": book_index,
        "bookName": book.name,
        "done": total,
        "total": total,
        "stage": "writing",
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
        return Err(AppError::BadRequest(EXPORT_CANCELLED_MSG.to_string()));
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
    Ok((chapters, Fetcher::Online(source)))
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

        let modern: ExportBooksRequest = serde_json::from_value(json!({
            "books": [],
            "format": "epub",
            "chapterRanges": { "u1": "1-10" },
            "folder": "C:/exports",
            "taskId": "export-123"
        }))
        .expect("modern payload should deserialize");
        assert_eq!(modern.folder.as_deref(), Some("C:/exports"));
        assert_eq!(modern.task_id.as_deref(), Some("export-123"));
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
}
