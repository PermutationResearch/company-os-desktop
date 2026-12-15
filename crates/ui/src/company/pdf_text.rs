//! Extract just the requested page from the already authorized bytes.
//! No file paths, open-URL actions or model calls cross this boundary.
use objc2::{
    class, msg_send,
    rc::{Allocated, Retained},
    runtime::AnyObject,
};
use objc2_foundation::{NSData, NSString};

#[link(name = "PDFKit", kind = "framework")]
unsafe extern "C" {}

pub(super) fn page_text(bytes: Vec<u8>, page: usize) -> Option<String> {
    let index = page.checked_sub(1)?;
    let data = NSData::from_vec(bytes);
    // SAFETY: PDFDocument is initialized from owned NSData. The page index is
    // bounds checked and we copy PDFPage.string before releasing the document.
    unsafe {
        let alloc: Allocated<AnyObject> = msg_send![class!(PDFDocument), alloc];
        let doc: Option<Retained<AnyObject>> = msg_send![alloc,initWithData:&*data];
        let doc = doc?;
        let count: usize = msg_send![&*doc, pageCount];
        if index >= count {
            return None;
        }
        let page: Option<Retained<AnyObject>> = msg_send![&*doc,pageAtIndex:index];
        let page = page?;
        let text: Option<Retained<NSString>> = msg_send![&*page, string];
        Some(text?.to_string()).filter(|s| !s.trim().is_empty())
    }
}
