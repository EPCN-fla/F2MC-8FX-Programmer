//! 面向用户的文本按调用线程选择语言。新线程默认中文，不影响 CLI 或其他会话。

use std::cell::Cell;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Language {
    English,
    Chinese,
}

thread_local! {
    static LANGUAGE: Cell<Language> = const { Cell::new(Language::Chinese) };
}

/// 仅设置当前线程。GUI 主线程和后台任务线程分别调用。
pub fn set_language(language: Language) {
    LANGUAGE.set(language);
}

pub(crate) fn language() -> Language {
    LANGUAGE.get()
}

pub fn tr(en: &'static str, zh: &'static str) -> &'static str {
    match language() {
        Language::English => en,
        Language::Chinese => zh,
    }
}

// format! 要求字面量；两个模板均在编译时检查，只格式化被选中的一个。
macro_rules! tr_format {
    ($en:literal, $zh:literal $(, $arg:expr)* $(,)?) => {
        match $crate::i18n::language() {
            $crate::i18n::Language::English => format!($en $(, $arg)*),
            $crate::i18n::Language::Chinese => format!($zh $(, $arg)*),
        }
    };
}
pub(crate) use tr_format;
