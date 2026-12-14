use super::*;
use crate::git_view::{ReviewLine, ReviewSide, SplitRow, split_patch};

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = RefCell<Vec<SplitRow>>]
    struct SplitDiffRows;

    unsafe impl NSObjectProtocol for SplitDiffRows {}

    unsafe impl NSTableViewDataSource for SplitDiffRows {
        #[unsafe(method(numberOfRowsInTableView:))]
        fn row_count(&self, _table: &NSTableView) -> isize {
            self.ivars().borrow().len() as isize
        }

        #[unsafe(method_id(tableView:objectValueForTableColumn:row:))]
        fn cell_text(
            &self,
            table: &NSTableView,
            column: Option<&NSTableColumn>,
            index: isize,
        ) -> Option<Retained<AnyObject>> {
            self.object_for_row(column, index, dark_appearance(table))
        }
    }
);

impl SplitDiffRows {
    fn object_for_row(
        &self,
        column: Option<&NSTableColumn>,
        index: isize,
        dark: bool,
    ) -> Option<Retained<AnyObject>> {
        let rows = self.ivars().borrow();
        let row = usize::try_from(index)
            .ok()
            .and_then(|index| rows.get(index));
        let (Some(row), Some(column)) = (row, column) else {
            return None;
        };
        let line = if column
            .identifier()
            .isEqualToString(&NSString::from_str("before"))
        {
            row.before.as_ref()
        } else {
            row.after.as_ref()
        };
        let Some(line) = line else {
            return None;
        };
        let marker = match line.kind {
            DiffLineKind::Addition => '+',
            DiffLineKind::Deletion => '−',
            _ => ' ',
        };
        let text = line.number.map_or_else(
            || line.text.clone(),
            |number| format!("{number:>4} {marker} {}", line.text),
        );
        let value = NSMutableAttributedString::initWithString(
            NSMutableAttributedString::alloc(),
            &NSString::from_str(&text),
        );
        let color = diff_color(line.kind, dark);
        let full = NSRange::new(0, value.length());
        unsafe {
            value.addAttribute_value_range(NSFontAttributeName, &diff_font(), full);
            value.addAttribute_value_range(NSForegroundColorAttributeName, &color, full);
        }
        Some(value.into())
    }
}

pub(super) struct SplitDiff {
    pub(super) scroll: Retained<NSScrollView>,
    table: Retained<NSTableView>,
    // NSTableView holds the data source weakly.
    rows: Retained<SplitDiffRows>,
}

impl SplitDiff {
    pub(super) fn new(mtm: MainThreadMarker, frame: NSRect, parent: &NSView) -> Self {
        let rows: Retained<SplitDiffRows> = unsafe {
            msg_send![
                super(SplitDiffRows::alloc(mtm).set_ivars(RefCell::new(Vec::new()))),
                init
            ]
        };
        let scroll = NSScrollView::initWithFrame(NSScrollView::alloc(mtm), frame);
        scroll.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        scroll.setBorderType(NSBorderType::BezelBorder);
        scroll.setHasVerticalScroller(true);
        scroll.setAutohidesScrollers(true);
        let view_frame = rect(0., 0., frame.size.width - 2., frame.size.height);
        let table = NSTableView::initWithFrame(NSTableView::alloc(mtm), view_frame);
        table.setStyle(NSTableViewStyle::Plain);
        table.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
        table.setAllowsColumnReordering(false);
        table.setAllowsColumnResizing(false);
        table.setColumnAutoresizingStyle(
            NSTableViewColumnAutoresizingStyle::UniformColumnAutoresizingStyle,
        );
        table.setGridStyleMask(NSTableViewGridLineStyle::SolidVerticalGridLineMask);
        table.setUsesAlternatingRowBackgroundColors(true);
        table.setRowSizeStyle(NSTableViewRowSizeStyle::Custom);
        table.setRowHeight(18.);
        table.setAccessibilityLabel(Some(&NSString::from_str("Side-by-side diff")));
        for (identifier, title) in [("before", "Before"), ("after", "After")] {
            let column = NSTableColumn::initWithIdentifier(
                NSTableColumn::alloc(mtm),
                &NSString::from_str(identifier),
            );
            column.setTitle(&NSString::from_str(title));
            column.setWidth((frame.size.width - 8.) / 2.);
            column.setResizingMask(NSTableColumnResizingOptions::AutoresizingMask);
            let cell =
                NSTextFieldCell::initTextCell(NSTextFieldCell::alloc(mtm), &NSString::from_str(""));
            cell.setUsesSingleLineMode(true);
            cell.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
            cell.setTruncatesLastVisibleLine(true);
            cell.setEditable(false);
            unsafe { column.setDataCell(&cell) };
            table.addTableColumn(&column);
        }
        unsafe { table.setDataSource(Some(ProtocolObject::from_ref(&*rows))) };
        scroll.setDocumentView(Some(&table));
        scroll.setHidden(true);
        parent.addSubview(&scroll);
        Self {
            scroll,
            table,
            rows,
        }
    }

    pub(super) fn show_patch(&self, patch: &str) {
        let rows = split_patch(patch);
        let has_rows = !rows.is_empty();
        self.rows.ivars().replace(rows);
        self.table.reloadData();
        // Deselecting these read-only rows needs no sender.
        unsafe { self.table.deselectAll(None) };
        if has_rows {
            self.table.scrollRowToVisible(0);
        }
    }

    pub(super) fn selected_lines(&self) -> Vec<ReviewLine> {
        let rows = self.rows.ivars().borrow();
        let Some(row) = usize::try_from(self.table.selectedRow())
            .ok()
            .and_then(|index| rows.get(index))
        else {
            return Vec::new();
        };
        let mut sides = [ReviewSide::After, ReviewSide::Before];
        if self.table.clickedColumn() == 0 {
            sides.swap(0, 1);
        }
        sides
            .into_iter()
            .filter_map(|side| row.review_line(side))
            .collect()
    }

    pub(super) fn select_first_addition_for_snapshot(&self) {
        let row = self.rows.ivars().borrow().iter().position(|row| {
            row.after
                .as_ref()
                .is_some_and(|line| matches!(line.kind, DiffLineKind::Addition))
        });
        if let Some(row) = row {
            self.table.selectRowIndexes_byExtendingSelection(
                &objc2_foundation::NSIndexSet::indexSetWithIndex(row),
                false,
            );
        }
    }

    pub(super) fn show_hunk(&self, header: &str) -> bool {
        let row = self.rows.ivars().borrow().iter().position(|row| {
            row.before
                .as_ref()
                .is_some_and(|line| line.number.is_none() && line.text == header)
        });
        if let Some(row) = row {
            self.table.scrollRowToVisible(row as isize);
            true
        } else {
            false
        }
    }
}
