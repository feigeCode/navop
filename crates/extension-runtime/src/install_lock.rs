//! 扩展安装/卸载的目标级串行化。
//!
//! 同一安装目标（kind + 安装名）的“备份 → 复制 → 校验”必须原子完成，
//! 否则并发安装或安装/卸载交错会互相覆盖目录、误删对方的备份。
//! 本模块只提供进程内互斥；跨进程场景仍由 staging 与校验兜底。

use std::{
    collections::HashMap,
    path::Path,
    sync::{Arc, Mutex, MutexGuard, OnceLock, Weak},
};

use crate::extension::ExtensionKind;

type TargetKey = String;

fn target_key(root: &Path, name: &str) -> TargetKey {
    let target = root.join(name);
    // 规范化最深的已存在祖先：目标甚至 kind 根目录尚未创建时，也必须解析
    // `/var` → `/private/var` 一类路径别名，否则创建目录前后会换锁。
    let mut missing = Vec::new();
    let mut existing = target.as_path();
    let target = loop {
        if let Ok(mut existing) = existing.canonicalize() {
            for component in missing.iter().rev() {
                existing.push(component);
            }
            break existing;
        }
        let Some(name) = existing.file_name() else {
            break target;
        };
        missing.push(name.to_os_string());
        let Some(parent) = existing.parent() else {
            break target;
        };
        existing = parent;
    };
    let key = target.to_string_lossy().into_owned();
    // 默认 macOS/Windows 文件系统不区分大小写。大小写敏感卷上多串行化
    // 少量别名不会破坏正确性；Linux 保持精确路径语义。
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    let key = key.to_lowercase();
    key
}

fn registry() -> &'static Mutex<HashMap<TargetKey, Weak<Mutex<()>>>> {
    static REGISTRY: OnceLock<Mutex<HashMap<TargetKey, Weak<Mutex<()>>>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 取得规范化目标路径对应的互斥体；无持有者时自动回收注册项。
fn handle_for(root: &Path, name: &str) -> Arc<Mutex<()>> {
    let mut registry = match registry().lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    let key = target_key(root, name);
    if let Some(handle) = registry.get(&key).and_then(Weak::upgrade) {
        return handle;
    }
    let handle = Arc::new(Mutex::new(()));
    registry.insert(key, Arc::downgrade(&handle));
    handle
}

/// 获取目标锁；持有期间禁止同一目标的其它安装/卸载进入。
///
/// 锁中毒（持有者 panic）时取回内部数据继续使用：目标目录本身由
/// 备份/恢复逻辑兜底，不能因为一次 panic 让后续安装永久失败。
pub(crate) fn acquire(handle: &Arc<Mutex<()>>) -> MutexGuard<'_, ()> {
    match handle.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// 持有 Arc 所有权的锁 guard，确保锁本体不会在 guard 之前释放。
pub(crate) struct TargetGuard {
    // 字段声明顺序即 drop 顺序：必须先释放 MutexGuard，再释放其 Arc 所有者。
    _guard: MutexGuard<'static, ()>,
    _handle: Arc<Mutex<()>>,
}

pub(crate) fn acquire_target(kind_root: &Path, name: &str) -> TargetGuard {
    let handle = handle_for(kind_root, name);
    // 仅临时延长 Arc 借用来组成自引用 guard；Arc 本身保存在同一结构中，
    // drop 顺序先释放 MutexGuard，再释放 Arc，不会泄漏或产生悬垂引用。
    let handle_ref = unsafe { &*(&handle as *const Arc<Mutex<()>>) };
    let guard = acquire(handle_ref);
    TargetGuard {
        _guard: guard,
        _handle: handle,
    }
}

pub(crate) fn acquire_language_bundle(
    bundle_root: &Path,
    language_root: &Path,
    id: &str,
    languages: &[String],
) -> Vec<TargetGuard> {
    // 普通调用方统一走此函数：先持 bundle 锁，保证 manifest 不会被重装替换。
    let bundle = acquire_target(bundle_root, id);
    lock_language_children(language_root, bundle, languages)
}

fn lock_language_children(
    language_root: &Path,
    bundle: TargetGuard,
    languages: &[String],
) -> Vec<TargetGuard> {
    let mut languages = languages.to_vec();
    languages.sort_by_key(|language| target_key(language_root, language));
    languages.dedup_by(|a, b| target_key(language_root, a) == target_key(language_root, b));
    let mut guards = Vec::with_capacity(languages.len() + 1);
    guards.push(bundle);
    guards.extend(
        languages
            .iter()
            .map(|language| acquire_target(language_root, language)),
    );
    guards
}

pub(crate) fn acquire_language_bundle_uninstall(
    extensions_root: &Path,
    id: &str,
    dir: &std::path::Path,
) -> anyhow::Result<Vec<TargetGuard>> {
    // bundle 锁必须先于 manifest 读取，防止等待期间读到旧 children、
    // 随后却按新 manifest 删除未加锁的目标。
    let bundle = acquire_target(
        &extensions_root.join(ExtensionKind::LanguageBundle.dir_name()),
        id,
    );
    let languages = crate::extension::language_bundle_provider::tracked_languages(dir)?;
    let language_root = extensions_root.join(ExtensionKind::Language.dir_name());
    Ok(lock_language_children(&language_root, bundle, &languages))
}

#[cfg(test)]
mod tests {
    use super::{acquire, handle_for};
    use std::sync::Arc;

    #[test]
    fn target_guard_keeps_mutex_owner_alive() {
        let root = std::path::Path::new("/tmp/navop-install-lock-tests/composite");
        let target = super::acquire_target(root, "owned-guard");
        let handle = handle_for(root, "owned-guard");
        assert!(handle.try_lock().is_err());
        drop(target);
        assert!(handle.try_lock().is_ok());
    }

    #[test]
    fn same_target_shares_one_handle() {
        let root = std::path::Path::new("/tmp/navop-install-lock-tests/composite");
        let a = handle_for(root, "alpha");
        let b = handle_for(root, "alpha");
        assert!(Arc::ptr_eq(&a, &b));

        let other_name = handle_for(root, "beta");
        let other_kind = handle_for(
            std::path::Path::new("/tmp/navop-install-lock-tests/database_drivers"),
            "alpha",
        );
        assert!(!Arc::ptr_eq(&a, &other_name));
        assert!(!Arc::ptr_eq(&a, &other_kind));
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    #[test]
    fn case_aliases_share_one_handle() {
        let root = std::path::Path::new("/tmp/navop-install-lock-tests/composite");
        let upper = handle_for(root, "Foo");
        let lower = handle_for(root, "foo");
        assert!(Arc::ptr_eq(&upper, &lower));
    }

    #[test]
    fn acquire_excludes_concurrent_acquire_of_same_target() {
        let handle = handle_for(std::path::Path::new("/tmp"), "serialized");
        let guard = acquire(&handle);
        assert!(handle.try_lock().is_err());
        drop(guard);
        assert!(handle.try_lock().is_ok());
    }

    #[test]
    fn acquire_recovers_from_poisoned_handle() {
        let handle = handle_for(std::path::Path::new("/tmp"), "poisoned");
        let poisoner = Arc::clone(&handle);
        let _ = std::thread::spawn(move || {
            let _guard = poisoner.lock().expect("first lock");
            panic!("poison the target lock");
        })
        .join();

        let guard = acquire(&handle);
        drop(guard);
    }
}
