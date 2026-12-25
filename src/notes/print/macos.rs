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
    NSAppearance, NSAppearanceCustomization, NSAppearanceNameAqua, NSApplication, NSBaselineOffsetAttributeName, NSAttributedStringDocumentFormats,
    NSAttributedStringNSStringDrawing,
    NSCharacterEncodingDocumentOption, NSDocumentTypeDocumentOption, NSHTMLTextDocumentType, NSParagraphStyle,
    NSParagraphStyleAttributeName, NSPrintInfo, NSPrintOperation, NSPrintPanelOptions, NSPrintingPaginationMode,
    NSTextAlignment, NSTextStorage, NSTextTab, NSTextView,
};
use objc2_foundation::{
    NSArray, NSAttributedString, NSCopying, NSData, NSDictionary, NSMutableCopying, NSNumber, NSPoint, NSRange, NSRect, NSSize, NSString,
    NSUTF8StringEncoding,
};

use crate::notes::markdown::html::{mark_edges, picture_drops, ITEM_HANG_EM};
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
    lower_equations(&storage, &picture_drops(html).collect::<Vec<_>>());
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

/// AppKit's HTML reader stands every picture on its line of text and drops
/// `vertical-align`: an equation goes down by its own part of `drops` (in
/// points, one for each picture of the page).
fn lower_equations(storage: &NSTextStorage, drops: &[f32]) {
    const PICTURE: u16 = 0xfffc;
    if drops.iter().all(|d| *d == 0.0) {
        return;
    }
    let string = storage.string();
    let places: Vec<usize> = (0..storage.length()).filter(|&i| string.characterAtIndex(i) == PICTURE).collect();
    // The note may have that character itself, or AppKit may have left one out.
    if places.len() != drops.len() {
        return;
    }
    storage.beginEditing();
    for (at, drop) in places.into_iter().zip(drops).filter(|(_, d)| **d > 0.0) {
        let offset = NSNumber::new_f64(-f64::from(*drop));
        // SAFETY: a number for the baseline offset attribute, inside the text.
        unsafe { storage.addAttribute_value_range(NSBaselineOffsetAttributeName, &offset, NSRange::new(at, 1)) };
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
