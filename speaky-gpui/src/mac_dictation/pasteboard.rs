//! Publish only promised text while the editor performs Cmd+V. A provider
//! callback means *some* consumer requested it, not necessarily the target.
//! Prefer AX confirmation whenever possible, and never undo a later copy.
use super::*;
use objc::{
    declare::ClassDecl,
    rc::StrongPtr,
    runtime::{Class, Protocol, Sel},
};
use std::{
    cell::RefCell,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, OnceLock,
    },
};

struct Promise {
    text: String,
    read: Arc<AtomicBool>,
}

extern "C" fn provide(this: &Object, _: Sel, _: *mut Object, item: *mut Object, ty: *mut Object) {
    unsafe {
        let raw = *this.get_ivar::<*mut c_void>("payload");
        if let Some(promise) = raw.cast::<Promise>().as_ref() {
            let value = CFString::new(&promise.text);
            let ok: BOOL =
                msg_send![item, setString: value.as_concrete_TypeRef() as *mut Object forType: ty];
            if ok == YES {
                promise.read.store(true, Ordering::Release);
            }
        }
    }
}

extern "C" fn release(this: &mut Object, _: Sel) {
    unsafe {
        let raw = *this.get_ivar::<*mut c_void>("payload");
        if !raw.is_null() {
            drop(Box::from_raw(raw.cast::<Promise>()));
        }
        let _: () = msg_send![super(this, class!(NSObject)), dealloc];
    }
}

fn provider_class() -> &'static Class {
    static CLASS: OnceLock<&Class> = OnceLock::new();
    CLASS.get_or_init(|| {
        let mut cls = ClassDecl::new("SpeakyPasteProviderV1", class!(NSObject)).unwrap();
        cls.add_ivar::<*mut c_void>("payload");
        if let Some(p) = Protocol::get("NSPasteboardItemDataProvider") {
            cls.add_protocol(p);
        }
        unsafe {
            cls.add_method(
                sel!(pasteboard:item:provideDataForType:),
                provide as extern "C" fn(&Object, Sel, *mut Object, *mut Object, *mut Object),
            );
            cls.add_method(sel!(dealloc), release as extern "C" fn(&mut Object, Sel));
        }
        cls.register()
    })
}

fn snapshot(board: *mut Object) -> Option<StrongPtr> {
    unsafe {
        let items: *mut Object = msg_send![board, pasteboardItems];
        // AppKit returns nil on read failure and an empty array on an empty
        // board. Sending count to nil would lose the user's previous copy.
        if items.is_null() {
            return None;
        }
        let count: usize = msg_send![items, count];
        let copies = StrongPtr::new(msg_send![class!(NSMutableArray), new]);
        for index in 0..count {
            let item: *mut Object = msg_send![items, objectAtIndex: index];
            let copy = StrongPtr::new(msg_send![class!(NSPasteboardItem), new]);
            let types: *mut Object = msg_send![item, types];
            let type_count: usize = msg_send![types, count];
            if type_count == 0 {
                return None;
            }
            for index in 0..type_count {
                let kind: *mut Object = msg_send![types, objectAtIndex: index];
                let data: *mut Object = msg_send![item, dataForType: kind];
                if data.is_null() {
                    return None;
                }
                let copied: BOOL = msg_send![*copy, setData: data forType: kind];
                if copied != YES {
                    return None;
                }
            }
            let _: () = msg_send![*copies, addObject: *copy];
        }
        Some(copies)
    }
}

// setString:forType: can replace data without declaring a new owner.
// Only compare content during cleanup or handoff. Reading our own promise
// while waiting for the editor would manufacture a false read receipt.
#[derive(Clone)]
struct Published {
    types: StrongPtr,
    text: CFString,
}
impl Published {
    fn matches(&self, board: *mut Object) -> bool {
        unsafe {
            let types: *mut Object = msg_send![board, types];
            let same_types: BOOL = msg_send![types, isEqualToArray:*self.types];
            if same_types != YES {
                return false;
            }
            let kind = CFString::new("public.utf8-plain-text");
            let value: CFStringRef =
                msg_send![board,stringForType:kind.as_concrete_TypeRef() as *mut Object];
            !value.is_null() && CFString::wrap_under_get_rule(value) == self.text
        }
    }
}

#[derive(Clone)]
struct Pending {
    board: usize,
    change: isize,
    saved: StrongPtr,
    published: Published,
}

thread_local! {
    // Two dictations can finish before the first verification timer fires.
    // Both must restore the original items, never the temporary transcript.
    static PENDING: RefCell<Option<Pending>> = const { RefCell::new(None) };
}

pub(super) struct Pasteboard {
    board: StrongPtr,
    saved: StrongPtr,
    change: isize,
    read: Arc<AtomicBool>,
    _provider: StrongPtr,
    published: Option<Published>,
    restore: bool,
}

impl Pasteboard {
    pub(super) fn put(text: &str) -> Option<Self> {
        let board = unsafe { msg_send![class!(NSPasteboard), generalPasteboard] };
        Self::on(board, text)
    }

    pub(super) fn on(board: *mut Object, text: &str) -> Option<Self> {
        unsafe {
            let initial: isize = msg_send![board, changeCount];
            let saved = PENDING
                .with(|active| active.borrow().clone())
                .filter(|last| {
                    last.board == board as usize
                        && last.change == initial
                        && last.published.matches(board)
                })
                .map(|last| last.saved)
                .or_else(|| snapshot(board))?;
            let read = Arc::new(AtomicBool::new(false));
            let payload = Box::new(Promise {
                text: text.to_owned(),
                read: read.clone(),
            });
            let provider = StrongPtr::new(msg_send![provider_class(), new]);
            (**provider).set_ivar("payload", Box::into_raw(payload).cast::<c_void>());
            let item = StrongPtr::new(msg_send![class!(NSPasteboardItem), new]);
            let kind = CFString::new("public.utf8-plain-text");
            let types: *mut Object = msg_send![class!(NSArray), arrayWithObject: kind.as_concrete_TypeRef() as *mut Object];
            let ok: BOOL = msg_send![*item, setDataProvider:*provider forTypes:types];
            if ok != YES {
                return None;
            }
            // Common clipboard history tools honor these marker types.
            let empty: *mut Object = msg_send![class!(NSData), data];
            for ty in [
                "org.nspasteboard.TransientType",
                "org.nspasteboard.ConcealedType",
                "org.nspasteboard.AutoGeneratedType",
            ] {
                let marker = CFString::new(ty);
                let _: BOOL = msg_send![*item,setData:empty forType:marker.as_concrete_TypeRef() as *mut Object];
            }
            let objects: *mut Object = msg_send![class!(NSArray),arrayWithObject:*item];
            let now: isize = msg_send![board, changeCount];
            if now != initial {
                return None;
            }
            // Keep a transient dictation off Universal Clipboard.
            let change: isize = msg_send![board,prepareForNewContentsWithOptions:1usize];
            let mut session = Self {
                board: StrongPtr::retain(board),
                saved,
                change,
                read,
                _provider: provider,
                published: None,
                restore: true,
            };
            let ok: BOOL = msg_send![board,writeObjects:objects];
            if ok != YES || !session.is_current() {
                return None;
            }
            let types: *mut Object = msg_send![board, types];
            if types.is_null() {
                return None;
            }
            let published = Published {
                types: StrongPtr::new(msg_send![types, copy]),
                text: CFString::new(text),
            };
            session.published = Some(published.clone());
            PENDING.with(|pending| {
                *pending.borrow_mut() = Some(Pending {
                    board: board as usize,
                    change,
                    saved: session.saved.clone(),
                    published,
                })
            });
            Some(session)
        }
    }

    pub(super) fn was_read(&self) -> bool {
        self.read.load(Ordering::Acquire)
    }
    pub(super) fn is_current(&self) -> bool {
        let change: isize = unsafe { msg_send![*self.board, changeCount] };
        self.change == change
    }
    fn unchanged(&self) -> bool {
        self.is_current()
            && self
                .published
                .as_ref()
                .is_none_or(|p| p.matches(*self.board))
            && self.is_current()
    }

    // No paste occurred. Make the transcript immediately available without
    // relying on a live provider (including after exiting Speaky).
    pub(super) fn manual(&mut self, text: &str) -> bool {
        if !self.unchanged() {
            self.restore = false;
            return false;
        }
        unsafe {
            let value = CFString::new(text);
            let kind = CFString::new("public.utf8-plain-text");
            let ok: BOOL = msg_send![*self.board,setString:value.as_concrete_TypeRef() as *mut Object forType:kind.as_concrete_TypeRef() as *mut Object];
            self.restore = ok != YES;
            ok == YES
        }
    }
}

impl Drop for Pasteboard {
    fn drop(&mut self) {
        PENDING.with(|p| {
            let mut pending = p.borrow_mut();
            if pending.as_ref().is_some_and(|entry| {
                entry.board == *self.board as usize && entry.change == self.change
            }) {
                *pending = None;
            }
        });
        if self.restore && self.unchanged() {
            unsafe {
                let _: isize = msg_send![*self.board, clearContents];
                let count: usize = msg_send![*self.saved, count];
                if count > 0 {
                    let ok: BOOL = msg_send![*self.board,writeObjects:*self.saved];
                    if ok != YES {
                        log::warn!("Could not restore the original pasteboard");
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc::rc::autoreleasepool;
    // Never change the user's general pasteboard in tests.
    fn isolated(f: impl FnOnce(*mut Object)) {
        autoreleasepool(|| unsafe {
            let board: *mut Object = msg_send![class!(NSPasteboard), pasteboardWithUniqueName];
            assert!(!board.is_null());
            f(board);
            let _: () = msg_send![board, releaseGlobally];
        });
    }
    fn write(board: *mut Object, s: &str) {
        let ty = CFString::new("public.utf8-plain-text");
        let value = CFString::new(s);
        unsafe {
            let _: isize = msg_send![board, clearContents];
            let ok: BOOL = msg_send![board,setString:value.as_concrete_TypeRef() as *mut Object forType:ty.as_concrete_TypeRef() as *mut Object];
            assert_eq!(ok, YES);
        }
    }
    fn read(board: *mut Object) -> Option<String> {
        let ty = CFString::new("public.utf8-plain-text");
        unsafe {
            let value: CFStringRef =
                msg_send![board,stringForType:ty.as_concrete_TypeRef() as *mut Object];
            (!value.is_null()).then(|| CFString::wrap_under_get_rule(value).to_string())
        }
    }
    #[test]
    fn failed_item_lookup_is_not_an_empty_clipboard() {
        extern "C" fn unreadable(_: &Object, _: Sel) -> *mut Object {
            std::ptr::null_mut()
        }
        autoreleasepool(|| unsafe {
            let mut cls = ClassDecl::new("SpeakyUnreadableBoardTest", class!(NSObject)).unwrap();
            cls.add_method(
                sel!(pasteboardItems),
                unreadable as extern "C" fn(&Object, Sel) -> *mut Object,
            );
            let board = StrongPtr::new(msg_send![cls.register(), new]);
            assert!(snapshot(*board).is_none());
        });
    }

    #[test]
    fn promise_restores_multiformat_and_empty_clipboards() {
        isolated(|board| unsafe {
            let pb = Pasteboard::on(board, "测试 🎤").unwrap();
            assert!(!pb.was_read());
            assert_eq!(read(board).as_deref(), Some("测试 🎤"));
            assert!(pb.was_read());
            drop(pb);
            assert_eq!(read(board), None);
            write(board, "原有数据");
            let ty = CFString::new("public.html");
            let html = CFString::new("<b>原有数据</b>");
            let ok: BOOL = msg_send![board,setString:html.as_concrete_TypeRef() as *mut Object forType:ty.as_concrete_TypeRef() as *mut Object];
            assert_eq!(ok, YES);
            let pb = Pasteboard::on(board, "临时文本").unwrap();
            assert_eq!(read(board).as_deref(), Some("临时文本"));
            drop(pb);
            assert_eq!(read(board).as_deref(), Some("原有数据"));
            let result: CFStringRef =
                msg_send![board,stringForType:ty.as_concrete_TypeRef() as *mut Object];
            assert!(!result.is_null());
            assert_eq!(CFString::wrap_under_get_rule(result), html);
        });
    }
    #[test]
    fn restores_file_urls_in_order_with_binary_data() {
        isolated(|board| unsafe {
            let urls = ["file:///tmp/one.png", "file:///tmp/two.png"];
            let kind = CFString::new("public.file-url");
            let extra = CFString::new("org.speaky.test-binary");
            let bytes = [0u8, 255, 0, 37];
            let data: *mut Object =
                msg_send![class!(NSData), dataWithBytes:bytes.as_ptr() length:bytes.len()];
            let list = StrongPtr::new(msg_send![class!(NSMutableArray), new]);
            for url in urls {
                let item = StrongPtr::new(msg_send![class!(NSPasteboardItem), new]);
                let value = CFString::new(url);
                let ok: BOOL = msg_send![*item,setString:value.as_concrete_TypeRef() as *mut Object forType:kind.as_concrete_TypeRef() as *mut Object];
                assert_eq!(ok, YES);
                let ok: BOOL = msg_send![*item,setData:data forType:extra.as_concrete_TypeRef() as *mut Object];
                assert_eq!(ok, YES);
                let _: () = msg_send![*list, addObject:*item];
            }
            let _: isize = msg_send![board, clearContents];
            let ok: BOOL = msg_send![board,writeObjects:*list];
            assert_eq!(ok, YES);
            let pb = Pasteboard::on(board, "temporary").unwrap();
            assert_eq!(read(board).as_deref(), Some("temporary"));
            drop(pb);
            let items: *mut Object = msg_send![board, pasteboardItems];
            let count: usize = msg_send![items, count];
            assert_eq!(count, urls.len());
            for (i, url) in urls.iter().enumerate() {
                let item: *mut Object = msg_send![items,objectAtIndex:i];
                let value: CFStringRef =
                    msg_send![item,stringForType:kind.as_concrete_TypeRef() as *mut Object];
                assert!(!value.is_null());
                assert_eq!(&CFString::wrap_under_get_rule(value).to_string(), url);
                let restored: *mut Object =
                    msg_send![item,dataForType:extra.as_concrete_TypeRef() as *mut Object];
                let equal: BOOL = msg_send![data,isEqualToData:restored];
                assert_eq!(equal, YES);
            }
        })
    }
    #[test]
    fn consecutive_rex_pastes_are_single_line_and_restore_the_original() {
        isolated(|board| {
            let rex = PasteKind::for_bundle("com.superlogical.rex");
            write(board, "剪贴板原文");
            for (source, expected) in [
                ("第一句校验", "第一句校验"),
                ("第二句分行\n保留内容", "第二句分行 保留内容"),
                ("第三句 📝", "第三句 📝"),
                ("第四句\r\n\r\n合并测试", "第四句 合并测试"),
                ("第五句完成\n", "第五句完成"),
            ] {
                let payload = rex.prepare(source).unwrap();
                let clipboard = Pasteboard::on(board, &payload).unwrap();
                assert_eq!(read(board).as_deref(), Some(expected));
                assert!(clipboard.was_read());
                drop(clipboard);
                assert_eq!(read(board).as_deref(), Some("剪贴板原文"));
            }
        });
    }
    #[test]
    fn new_copy_wins_and_rapid_pastes_do_not_restore_transcript() {
        isolated(|board| {
            write(board, "original");
            let a = Pasteboard::on(board, "alpha").unwrap();
            assert_eq!(read(board).as_deref(), Some("alpha"));
            let b = Pasteboard::on(board, "beta").unwrap();
            drop(a);
            assert_eq!(read(board).as_deref(), Some("beta"));
            drop(b);
            assert_eq!(read(board).as_deref(), Some("original"));
            let mut c = Pasteboard::on(board, "gamma").unwrap();
            write(board, "new copy");
            assert!(!c.manual("gamma"));
            drop(c);
            assert_eq!(read(board).as_deref(), Some("new copy"));
        });
    }
    fn replace_in_place(board: *mut Object, text: &str, kind: &str) {
        let value = CFString::new(text);
        let ty = CFString::new(kind);
        unsafe {
            let ok: BOOL = msg_send![board,setString:value.as_concrete_TypeRef() as *mut Object forType:ty.as_concrete_TypeRef() as *mut Object];
            assert_eq!(ok, YES);
        }
    }
    #[test]
    fn in_place_edits_win_even_when_change_count_is_unchanged() {
        isolated(|board| {
            for had_reader in [false, true] {
                write(board, "original");
                let mut pb = Pasteboard::on(board, "temporary").unwrap();
                if had_reader {
                    assert_eq!(read(board).as_deref(), Some("temporary"));
                }
                replace_in_place(board, "fresh text", "public.utf8-plain-text");
                if !had_reader {
                    assert!(!pb.manual("temporary"));
                }
                drop(pb);
                assert_eq!(read(board).as_deref(), Some("fresh text"));
            }
        });
    }

    #[test]
    fn in_place_new_format_is_not_cleared() {
        isolated(|board| unsafe {
            write(board, "original");
            let pb = Pasteboard::on(board, "temporary").unwrap();
            assert_eq!(read(board).as_deref(), Some("temporary"));
            replace_in_place(board, "<b>new</b>", "public.html");
            drop(pb);
            let kind = CFString::new("public.html");
            let value: CFStringRef =
                msg_send![board,stringForType:kind.as_concrete_TypeRef() as *mut Object];
            assert!(!value.is_null());
            assert_eq!(
                CFString::wrap_under_get_rule(value).to_string(),
                "<b>new</b>"
            );
        });
    }

    #[test]
    fn rapid_paste_snapshots_in_place_changes() {
        isolated(|board| {
            write(board, "old");
            let first = Pasteboard::on(board, "first").unwrap();
            replace_in_place(board, "replacement", "public.utf8-plain-text");
            let second = Pasteboard::on(board, "second").unwrap();
            drop(first);
            assert_eq!(read(board).as_deref(), Some("second"));
            drop(second);
            assert_eq!(read(board).as_deref(), Some("replacement"));
        });
    }

    #[test]
    fn no_read_leaves_manual_paste_available() {
        isolated(|board| {
            let mut pb = Pasteboard::on(board, "需要粘贴").unwrap();
            assert!(!pb.was_read());
            assert!(pb.manual("需要粘贴"));
            drop(pb);
            assert_eq!(read(board).as_deref(), Some("需要粘贴"));
        });
    }
}
