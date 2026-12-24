mod app_delegate;
mod nacos_manager;

use std::cell::RefCell;

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::MainThreadMarker;
use objc2_app_kit::NSApplication;

use crate::app_delegate::AppDelegate;

thread_local! {
    /// 保证应用代理在应用生命周期内一直存活。
    static DELEGATE: RefCell<Option<Retained<AppDelegate>>> = const { RefCell::new(None) };
}

fn main() {
    let Some(mtm) = MainThreadMarker::new() else {
        eprintln!("Nacos 必须在主线程启动。");
        std::process::exit(1);
    };

    let app = NSApplication::sharedApplication(mtm);
    let delegate = AppDelegate::new(mtm);
    app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));

    DELEGATE.with(|slot| {
        *slot.borrow_mut() = Some(delegate);
    });

    app.run();
}
