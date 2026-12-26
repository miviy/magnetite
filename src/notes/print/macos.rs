//! The Mac's own print panel. AppKit reads the page's HTML into styled text,
//! a text view lays it out at the paper's width, and a print operation shows
//! the panel as a sheet on the window: printers, copies, pages, paper size,
//! a preview, and the PDF menu (Save as PDF, Open in Preview).
//!
//! The sheet returns at once and AppKit keeps the operation and its view
//! until the panel closes, so the window keeps drawing meanwhile.

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{AnyThread, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSAppearance, NSAppearanceCustomization, NSAppearanceNameAqua, NSApplication, NSAttachmentAttributeName, NSAttributedStringDocumentFormats,
    NSAttributedStringNSStringDrawing, NSCell,
    NSCharacterEncodingDocumentOption, NSDocumentTypeDocumentOption, NSHTMLTextDocumentType, NSKernAttributeName, NSParagraphStyle,
    NSParagraphStyleAttributeName, NSPrintInfo, NSPrintOperation, NSPrintPanelOptions, NSPrintingPaginationMode,
    NSTextAlignment, NSTextAttachment, NSTextStorage, NSTextTab, NSTextView,
};
use objc2_foundation::{
    NSArray, NSAttributedString, NSCopying, NSData, NSDictionary, NSMutableCopying, NSNumber, NSPoint, NSRange, NSRect, NSSize, NSString,
    NSUTF8StringEncoding,
};

use crate::notes::markdown::html::{mark_edges, picture_sizes, PictureSize, ITEM_HANG_EM};
use crate::notes::page::PaperMargins;

/// Show the print panel for `html`, titled `title` (the job's name, and the
/// file name "Save as PDF" suggests), with `margins` around its text. An
/// error means nothing was shown.
pub(super) fn print(html: &str, title: &str, margins: PaperMargins) -> Result<(), String> {
    let mtm = MainThreadMarker::new().ok_or("Printing has to start from the window.")?;
    let (view, info) = laid_out(mtm, html, margins)?;
    let operation = NSPrintOperation::printOperationWithView_printInfo(&view, &info);
    operation.setJobTitle(Some(&NSString::from_str(title)));
    operation.setShowsPrintPanel(true);
    operation.setShowsProgressPanel(true);
    let panel = operation.printPanel();
    panel.setOptions(
        panel.options()
            | NSPrintPanelOptions::ShowsCopies
            | NSPrintPanelOptions::ShowsPageRange
            | NSPrintPanelOptions::ShowsPaperSize
            | NSPrintPanelOptions::ShowsOrientation
            | NSPrintPanelOptions::ShowsScaling
            | NSPrintPanelOptions::ShowsPreview,
    );

    let app = NSApplication::sharedApplication(mtm);
    match app.keyWindow().or_else(|| app.mainWindow()) {
        // SAFETY: no delegate and no callback, which AppKit allows.
        Some(window) => unsafe {
            operation.runOperationModalForWindow_delegate_didRunSelector_contextInfo(&window, None, None, std::ptr::null_mut());
        },
        // No window to attach a sheet to: the panel opens on its own.
        None => {
            operation.runOperation();
        }
    }
    Ok(())
}

/// The page laid out in a text view the paper's width, and the print
/// settings for it: the shared ones with these margins and pagination.
fn laid_out(mtm: MainThreadMarker, html: &str, margins: PaperMargins) -> Result<(Retained<NSTextView>, Retained<NSPrintInfo>), String> {
    let text = styled_text(html)?;

    let info = NSPrintInfo::sharedPrintInfo().copy();
    let [left, right, top, bottom] = [margins.left, margins.right, margins.top, margins.bottom].map(f64::from);
    info.setLeftMargin(left);
    info.setRightMargin(right);
    info.setTopMargin(top);
    info.setBottomMargin(bottom);
    // One page wide, as many pages tall as the text needs.
    info.setHorizontalPagination(NSPrintingPaginationMode::Fit);
    info.setVerticalPagination(NSPrintingPaginationMode::Automatic);
    info.setHorizontallyCentered(false);
    info.setVerticallyCentered(false);

    let width = (info.paperSize().width - left - right).max(144.0);
    let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(width, 1.0));
    let view = NSTextView::initWithFrame(NSTextView::alloc(mtm), frame);
    view.setEditable(false);
    view.setSelectable(false);
    view.setDrawsBackground(false);
    view.setHorizontallyResizable(false);
    view.setVerticallyResizable(true);
    view.setMinSize(NSSize::new(width, 0.0));
    view.setMaxSize(NSSize::new(width, f64::MAX));
    view.setTextContainerInset(NSSize::new(0.0, 0.0));
    // Paper is white: print in the light look even when the Mac is in dark mode.
    // SAFETY: an AppKit constant, read on the main thread.
    if let Some(light) = NSAppearance::appearanceNamed(unsafe { NSAppearanceNameAqua }) {
        view.setAppearance(Some(&light));
    }
    // SAFETY: a text view made with `initWithFrame:` has its own text system.
    let (storage, layout, container) = unsafe { (view.textStorage(), view.layoutManager(), view.textContainer()) };
    let storage = storage.ok_or("The page could not be laid out.")?;
    storage.setAttributedString(&text);
    hang_list_items(&storage, mark_edges(html));
    size_pictures(&storage, &picture_sizes(html).collect::<Vec<_>>());
    if let (Some(layout), Some(container)) = (layout, container) {
        container.setWidthTracksTextView(true);
        layout.ensureLayoutForTextContainer(&container);
    }
    view.sizeToFit();
    Ok((view, info))
}

/// AppKit's HTML reader starts the first line of every paragraph at the
/// left edge: it keeps `margin-left` only for the lines after it and drops
/// `text-indent`, and it sets the space after a list item's mark at its
/// natural width. So each item (a plain paragraph indented at least one
/// hang) gets back its first line, which starts at its place in `edges` (in
/// em, one for each item), and the space after its mark becomes a tab to
/// where its other lines start: the mark hangs, and wrapped lines sit under
/// the text. A mark too wide for that keeps its space.
fn hang_list_items(storage: &NSTextStorage, mut edges: impl Iterator<Item = f32>) {
    const NO_BREAK_SPACE: u16 = 0xa0;
    let least_hang = f64::from(super::BODY_SIZE * ITEM_HANG_EM);
    // The least room between a mark and its text, in points.
    let least_gap = f64::from(super::BODY_SIZE) * 0.2;
    let string = storage.string();
    let len = storage.length();
    let tab = NSString::from_str("\t");
    let mut at = 0;
    storage.beginEditing();
    while at < len {
        let range = string.paragraphRangeForRange(NSRange::new(at, 0));
        at = (range.location + range.length).max(at + 1);
        // SAFETY: this attribute holds a paragraph style; no range is asked for.
        let style = unsafe { storage.attribute_atIndex_effectiveRange(NSParagraphStyleAttributeName, range.location, std::ptr::null_mut()) };
        let style = style.and_then(|s| s.downcast::<NSParagraphStyle>().ok());
        // Not table cells or AppKit's own lists.
        let Some(style) = style.filter(|s| s.headIndent() > least_hang - 0.5 && s.textBlocks().is_empty() && s.textLists().is_empty()) else {
            continue;
        };
        let text_edge = style.headIndent();
        let mark_edge = f64::from(edges.next().unwrap_or(0.0) * super::BODY_SIZE).min(text_edge);
        let item = style.mutableCopy();
        item.setFirstLineHeadIndent(mark_edge);
        // SAFETY: a left tab with no options.
        let stop = unsafe {
            NSTextTab::initWithTextAlignment_location_options(NSTextTab::alloc(), NSTextAlignment::Left, text_edge, &NSDictionary::new())
        };
        item.setTabStops(Some(&NSArray::from_retained_slice(&[stop])));
        // SAFETY: a paragraph style for the paragraph style attribute, inside the text.
        unsafe { storage.addAttribute_value_range(NSParagraphStyleAttributeName, &item, range) };
        // The space ending the mark ("•", "1000.", a box) is within its first few characters.
        let end = (range.location + range.length).min(range.location + 16);
        let Some(space) = (range.location..end).find(|&i| string.characterAtIndex(i) == NO_BREAK_SPACE) else {
            continue;
        };
        let mark = storage.attributedSubstringFromRange(NSRange::new(range.location, space - range.location));
        if mark_edge + mark.size().width + least_gap <= text_edge {
            storage.replaceCharactersInRange_withString(NSRange::new(space, 1), &tab);
        }
    }
    storage.endEditing();
}

/// The page's pictures, by where they are in its text.
fn pictures(storage: &NSTextStorage) -> Vec<(usize, Retained<NSTextAttachment>)> {
    let string = storage.string();
    let at = (0..storage.length()).filter(|&i| string.characterAtIndex(i) == 0xfffc);
    // SAFETY: this attribute holds an attachment; no range is asked for.
    let attachment = |i| unsafe { storage.attribute_atIndex_effectiveRange(NSAttachmentAttributeName, i, std::ptr::null_mut()) };
    // The note may have that character itself.
    at.filter_map(|i| Some((i, attachment(i)?.downcast::<NSTextAttachment>().ok()?))).collect()
}

/// The part of a picture that draws it, which AppKit lays out by the size of
/// its image.
fn image_cell(attachment: &NSTextAttachment) -> Option<Retained<NSCell>> {
    let cell: Retained<AnyObject> = attachment.attachmentCell()?.into();
    cell.downcast::<NSCell>().ok()
}

/// AppKit's HTML reader ignores the size the page gives a picture: a pixel of
/// it becomes a point. So each gets its own of `sizes`, one for each picture
/// of the page. It ignores margins too: the text before comes as close as
/// they say.
fn size_pictures(storage: &NSTextStorage, sizes: &[PictureSize]) {
    let pictures = pictures(storage);
    // AppKit may have left one out.
    if pictures.len() != sizes.len() {
        return;
    }
    storage.beginEditing();
    for ((at, attachment), size) in pictures.iter().zip(sizes) {
        let Some(cell) = image_cell(attachment) else { continue };
        let Some(image) = cell.image() else { continue };
        // The same picture may be on the page twice, in two sizes.
        let image = image.copy();
        image.setSize(NSSize::new(f64::from(size.width), f64::from(size.height)));
        cell.setImage(Some(&image));
        // Only the space before a picture can change.
        if let Some(before) = at.checked_sub(1).filter(|_| size.closer > 0.0) {
            let closer = NSNumber::new_f64(-f64::from(size.closer));
            // SAFETY: a number for the kerning attribute, inside the text.
            unsafe { storage.addAttribute_value_range(NSKernAttributeName, &closer, NSRange::new(before, 1)) };
        }
    }
    storage.endEditing();
}

/// The page's HTML as styled text, read as UTF-8.
fn styled_text(html: &str) -> Result<Retained<NSAttributedString>, String> {
    let data = NSData::with_bytes(html.as_bytes());
    let utf8 = NSNumber::new_usize(NSUTF8StringEncoding);
    // SAFETY: AppKit constants; the options are the documented key/value types.
    let result = unsafe {
        let keys = [NSDocumentTypeDocumentOption, NSCharacterEncodingDocumentOption];
        let values: [&AnyObject; 2] = [NSHTMLTextDocumentType.as_ref(), utf8.as_ref()];
        let options = NSDictionary::from_slices(&keys, &values);
        NSAttributedString::initWithData_options_documentAttributes_error(NSAttributedString::alloc(), &data, &options, None)
    };
    result.map_err(|e| format!("The page could not be laid out: {}", e.localizedDescription()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notes::{format::Format, print::{page, tests::on, Medium}};

    const CHILD: &str = "MAGNETITE_TEST_PRINT";

    /// AppKit lays pages out on the main thread only, and the test runner
    /// never gives that to a test. So the test starts this program again, and
    /// that does the checks before the runner starts.
    #[used]
    #[unsafe(link_section = "__DATA,__mod_init_func")]
    static BEFORE_MAIN: extern "C" fn() = before_main;

    extern "C" fn before_main() {
        if std::env::var_os(CHILD).is_none() {
            return;
        }
        let checks = std::panic::catch_unwind(|| check(MainThreadMarker::new().expect("the main thread")));
        std::process::exit(if checks.is_ok() { 0 } else { 1 });
    }

    #[test]
    fn pictures_print_at_their_size() {
        let out = std::process::Command::new(std::env::current_exe().unwrap()).env(CHILD, "1").output().unwrap();
        assert!(out.status.success(), "{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    }

    /// How large each picture of the page is laid out, and where in its line.
    fn laid(mtm: MainThreadMarker, html: &str) -> Vec<(NSSize, NSPoint)> {
        let (view, _) = laid_out(mtm, html, PaperMargins::default()).unwrap();
        // SAFETY: as in `laid_out`.
        let (storage, layout) = unsafe { (view.textStorage().unwrap(), view.layoutManager().unwrap()) };
        pictures(&storage).iter().map(|(at, _)| {
            let glyph = layout.glyphIndexForCharacterAtIndex(*at);
            (layout.attachmentSizeForGlyphAtIndex(glyph), layout.locationForGlyphAtIndex(glyph))
        }).collect()
    }

    fn check(mtm: MainThreadMarker) {
        let root = std::env::temp_dir().join(format!("magnetite-print-test-sizes-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        image::RgbaImage::from_pixel(600, 300, image::Rgba([9, 9, 9, 255])).save(root.join("a.png")).unwrap();
        let text = "So $x$ and \u{fffc} $\\frac{a}{b}$.\n\n$$E = mc^2$$\n\n![A|60](a.png)\n\n![B|120](a.png)\n";
        let html = page(text, "a.md", Format::Markdown, &root, on(Medium::TextView));
        let _ = std::fs::remove_dir_all(&root);
        let wanted: Vec<PictureSize> = picture_sizes(&html).collect();
        let found = laid(mtm, &html);
        println!("wanted {wanted:?}\nfound {found:?}");
        assert_eq!((wanted.len(), found.len()), (5, 5));
        for (wanted, (size, _)) in wanted.iter().zip(&found) {
            assert!((size.width - f64::from(wanted.width)).abs() < 0.01 && (size.height - f64::from(wanted.height)).abs() < 0.01);
        }
        // Against the text: a letter is no taller than its line, and a short
        // equation no wider than its letters would be.
        let body = f64::from(crate::notes::print::BODY_SIZE);
        assert!(found[0].0.height < 1.5 * body && found[2].0.width < 7.0 * body);
        assert_eq!((found[3].0.width, found[4].0.width), (60.0, 120.0));
        // The room around a letter is taken back.
        let loose = laid(mtm, &html.replace("margin:0 -", "margin:0 "));
        let closer = loose[0].1.x - found[0].1.x;
        assert!((closer - f64::from(wanted[0].closer)).abs() < 0.1, "{closer}");
    }
}
