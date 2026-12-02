//! Lays out the print preview HTML the web Desk shows (builder and classic
//! formats) as the rows of a paper page.
//!
//! The exported `FrappePrintBlock` struct has a label and six text slots, which
//! each `kind` uses as follows:
//!
//! | kind | slots |
//! | --- | --- |
//! | `title` | `text` page breadcrumb (not part of the page) |
//! | `letterhead` | `text` company, `label` address, `secondary` title, `col1` number, `col2` details |
//! | `heading` / `subheading` / `paragraph` | `text`, `secondary` |
//! | `split` | left `label`/`text`, right `secondary`/`col1`; `col2`/`col3` = left/right style |
//! | `fields` | `label`/`text`, `secondary`/`col1`, `col2`/`col3` |
//! | `table-header` / `table-row` | `label` index, `text` main, `secondary` other text, `col1..col4` numbers; `""` hides a column |

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PrintBlockViewModel {
    pub kind: String,
    pub label: String,
    pub text: String,
    pub secondary: String,
    pub col1: String,
    pub col2: String,
    pub col3: String,
    pub col4: String,
}

impl PrintBlockViewModel {
    pub fn new(kind: &str, text: impl Into<String>) -> Self {
        Self {
            kind: kind.to_owned(),
            text: text.into(),
            ..Self::default()
        }
    }
}

const MAX_DEPTH: usize = 128;
const VOID_TAGS: [&str; 8] = ["br", "hr", "img", "input", "meta", "link", "col", "wbr"];

#[derive(Debug, Default)]
struct Element {
    tag: String,
    attrs: Vec<(String, String)>,
    children: Vec<Node>,
}

#[derive(Debug)]
enum Node {
    Element(Element),
    Text(String),
}

impl Element {
    fn attr(&self, name: &str) -> &str {
        self.attrs
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
            .unwrap_or_default()
    }

    fn has_class(&self, class: &str) -> bool {
        self.attr("class").split_whitespace().any(|item| item == class)
    }

    fn elements(&self) -> impl Iterator<Item = &Element> {
        self.children.iter().filter_map(|node| match node {
            Node::Element(element) => Some(element),
            Node::Text(_) => None,
        })
    }

    fn find(&self, test: &dyn Fn(&Element) -> bool) -> Option<&Element> {
        self.elements().find_map(|child| {
            if test(child) {
                Some(child)
            } else {
                child.find(test)
            }
        })
    }

    fn find_class(&self, class: &str) -> Option<&Element> {
        self.find(&|element| element.has_class(class))
    }

    fn find_tag(&self, tag: &str) -> Option<&Element> {
        self.find(&|element| element.tag == tag)
    }

    fn all<'a>(&'a self, tag: &str, into: &mut Vec<&'a Element>) {
        for child in self.elements() {
            if child.tag == tag {
                into.push(child);
            } else {
                child.all(tag, into);
            }
        }
    }

    fn hidden(&self) -> bool {
        matches!(
            self.tag.as_str(),
            "script" | "style" | "svg" | "head" | "title"
        ) || self.attr("id") == "footer-html"
            || self.has_class("page-number")
            || self.attr("style").replace(' ', "").contains("display:none")
    }

    fn is_block(&self) -> bool {
        matches!(
            self.tag.as_str(),
            "div" | "p" | "table" | "tr" | "li" | "ul" | "ol" | "h1" | "h2" | "h3" | "h4" | "h5"
                | "h6" | "hr" | "section" | "tbody" | "thead" | "td" | "th" | "body" | "html"
        )
    }

    /// Visible text, one line per block element or `<br>`.
    fn lines(&self) -> Vec<String> {
        fn walk(element: &Element, lines: &mut Vec<String>) {
            for node in &element.children {
                match node {
                    Node::Text(text) => {
                        if let Some(line) = lines.last_mut() {
                            line.push_str(text);
                        }
                    }
                    Node::Element(child) if child.hidden() => {}
                    Node::Element(child) => {
                        let breaks = child.is_block() || child.tag == "br";
                        if breaks {
                            lines.push(String::new());
                        }
                        walk(child, lines);
                        if breaks {
                            lines.push(String::new());
                        } else if let Some(line) = lines.last_mut() {
                            line.push(' ');
                        }
                    }
                }
            }
        }
        let mut lines = vec![String::new()];
        walk(self, &mut lines);
        lines
            .iter()
            .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
            .filter(|line| !line.is_empty())
            .collect()
    }

    fn text(&self) -> String {
        self.lines().join(" ")
    }
}

fn decode_entities(raw: &str) -> String {
    if !raw.contains('&') {
        return raw.to_owned();
    }
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(start) = rest.find('&') {
        out.push_str(&rest[..start]);
        rest = &rest[start..];
        let decoded = rest.find(';').filter(|end| *end <= 10).and_then(|end| {
            let name = &rest[1..end];
            let value = match name {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                "nbsp" => Some(' '),
                _ => name
                    .strip_prefix("#x")
                    .and_then(|hex| u32::from_str_radix(hex, 16).ok())
                    .or_else(|| name.strip_prefix('#').and_then(|number| number.parse().ok()))
                    .and_then(char::from_u32),
            };
            value.map(|value| (value, end))
        });
        match decoded {
            Some((value, end)) => {
                out.push(value);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// End of the tag that starts `source`, skipping `>` inside quoted attributes.
fn tag_end(source: &str) -> Option<usize> {
    let mut quote = None;
    for (index, character) in source.char_indices() {
        match quote {
            Some(open) if character == open => quote = None,
            Some(_) => {}
            None if character == '"' || character == '\'' => quote = Some(character),
            None if character == '>' => return Some(index),
            None => {}
        }
    }
    None
}

fn parse_attributes(mut source: &str) -> Vec<(String, String)> {
    let mut attrs = Vec::new();
    loop {
        source = source.trim_start_matches(|c: char| c.is_whitespace() || c == '/');
        if source.is_empty() {
            return attrs;
        }
        let name_end = source
            .find(|c: char| c.is_whitespace() || c == '=' || c == '/')
            .unwrap_or(source.len())
            .max(source.chars().next().map_or(1, char::len_utf8));
        let name = source[..name_end].to_ascii_lowercase();
        source = source[name_end..].trim_start();
        let mut value = String::new();
        if let Some(rest) = source.strip_prefix('=') {
            let rest = rest.trim_start();
            match rest.chars().next() {
                Some(quote @ ('"' | '\'')) => {
                    let body = &rest[1..];
                    let end = body.find(quote).unwrap_or(body.len());
                    value = decode_entities(&body[..end]);
                    source = body.get(end + 1..).unwrap_or_default();
                }
                _ => {
                    let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
                    value = decode_entities(&rest[..end]);
                    source = &rest[end..];
                }
            }
        }
        attrs.push((name, value));
    }
}

/// A forgiving HTML tree builder: unknown or unbalanced markup never fails.
fn parse_html(html: &str) -> Element {
    let mut stack = vec![Element::default()];
    let mut rest = html;
    fn close(stack: &mut Vec<Element>) {
        if stack.len() > 1 {
            if let Some(element) = stack.pop() {
                if let Some(parent) = stack.last_mut() {
                    parent.children.push(Node::Element(element));
                }
            }
        }
    }
    fn push_text(stack: &mut [Element], text: &str) {
        if let Some(top) = stack.last_mut() {
            if !text.is_empty() {
                top.children.push(Node::Text(decode_entities(text)));
            }
        }
    }
    while !rest.is_empty() {
        let Some(start) = rest.find('<') else {
            push_text(&mut stack, rest);
            break;
        };
        push_text(&mut stack, &rest[..start]);
        rest = &rest[start..];
        if let Some(comment) = rest.strip_prefix("<!--") {
            rest = comment
                .find("-->")
                .map(|end| &comment[end + 3..])
                .unwrap_or_default();
            continue;
        }
        let next = rest[1..].chars().next();
        if !next.is_some_and(|c| c.is_ascii_alphabetic() || c == '/' || c == '!') {
            push_text(&mut stack, "<");
            rest = &rest[1..];
            continue;
        }
        let Some(end) = tag_end(rest) else {
            break;
        };
        let inside = &rest[1..end];
        rest = &rest[end + 1..];
        if inside.starts_with('!') {
            continue;
        }
        if let Some(name) = inside.strip_prefix('/') {
            let name = name.trim().to_ascii_lowercase();
            if let Some(position) = stack.iter().rposition(|element| element.tag == name) {
                while position > 0 && stack.len() > position {
                    close(&mut stack);
                }
            }
            continue;
        }
        let name_end = inside
            .find(|c: char| c.is_whitespace() || c == '/')
            .unwrap_or(inside.len());
        let tag = inside[..name_end].to_ascii_lowercase();
        let element = Element {
            attrs: parse_attributes(&inside[name_end..]),
            tag: tag.clone(),
            children: Vec::new(),
        };
        if tag == "script" || tag == "style" {
            let closing = format!("</{tag}");
            let lowered = rest.to_ascii_lowercase();
            let skip = lowered.find(&closing).unwrap_or(rest.len());
            rest = &rest[skip..];
            rest = rest.find('>').map(|end| &rest[end + 1..]).unwrap_or_default();
            continue;
        }
        let leaf = VOID_TAGS.contains(&tag.as_str()) || inside.ends_with('/') || stack.len() >= MAX_DEPTH;
        stack.push(element);
        if leaf {
            close(&mut stack);
        }
    }
    while stack.len() > 1 {
        close(&mut stack);
    }
    stack.pop().unwrap_or_default()
}

#[derive(Debug, Default)]
struct Item {
    label: String,
    value: String,
    style: &'static str,
}

fn is_column(element: &Element) -> bool {
    element.has_class("column") || element.has_class("column-break")
}

fn field_item(element: &Element) -> Option<Item> {
    let style = element.attr("style").replace(' ', "");
    let bold = style.contains("font-weight:bold")
        || style.contains("font-weight:700")
        || element.has_class("important");
    let (label, value) = if element.has_class("data-field") {
        (element.find_tag("label"), element.find_class("value"))
    } else {
        (element.find_class("label"), element.find_class("value"))
    };
    let label = label
        .map(|label| label.text().trim_end_matches(':').trim().to_owned())
        .unwrap_or_default();
    let value = value
        .map(|value| {
            if value.find_tag("svg").is_some() && value.text().is_empty() {
                "✓".to_owned()
            } else {
                value.lines().join("\n")
            }
        })
        .unwrap_or_default();
    (!label.is_empty() || !value.is_empty()).then_some(Item {
        label,
        value,
        style: if bold { "bold" } else { "" },
    })
}

fn column_items(element: &Element, items: &mut Vec<Item>) {
    for node in &element.children {
        match node {
            Node::Text(text) => {
                let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
                if !text.is_empty() {
                    items.push(Item {
                        value: text,
                        style: "muted",
                        ..Item::default()
                    });
                }
            }
            Node::Element(child) if child.hidden() => {}
            Node::Element(child) if child.has_class("data-field") || child.has_class("field") => {
                items.extend(field_item(child));
            }
            Node::Element(child) => column_items(child, items),
        }
    }
}

fn section_rows(columns: &[&Element], blocks: &mut Vec<PrintBlockViewModel>) {
    let items: Vec<Vec<Item>> = columns
        .iter()
        .map(|column| {
            let mut items = Vec::new();
            column_items(column, &mut items);
            items
        })
        .collect();
    let height = items.iter().map(Vec::len).max().unwrap_or(0);
    for row in 0..height {
        let cell = |column: usize| items.get(column).and_then(|items| items.get(row));
        let text = |column: usize| {
            cell(column)
                .map(|item| (item.label.clone(), item.value.clone(), item.style.to_owned()))
                .unwrap_or_default()
        };
        if items.len() <= 2 {
            let (label, value, left_style) = text(0);
            let (secondary, col1, right_style) = text(1);
            blocks.push(PrintBlockViewModel {
                kind: "split".to_owned(),
                label,
                text: value,
                secondary,
                col1,
                col2: left_style,
                col3: right_style,
                col4: if items.len() == 2 { "two" } else { "" }.to_owned(),
            });
        } else {
            for start in (0..items.len()).step_by(3) {
                if (start..start + 3).all(|column| cell(column).is_none()) {
                    continue;
                }
                let (first, second, third) = (text(start), text(start + 1), text(start + 2));
                blocks.push(PrintBlockViewModel {
                    kind: "fields".to_owned(),
                    label: first.0,
                    text: first.1,
                    secondary: second.0,
                    col1: second.1,
                    col2: third.0,
                    col3: third.1,
                    col4: String::new(),
                });
            }
        }
    }
}

fn cell_text(cell: &Element) -> String {
    let mut lines = match cell.find_class("cell-lines") {
        Some(merged) => {
            let parts: Vec<String> = merged
                .elements()
                .map(Element::text)
                .filter(|part| !part.is_empty())
                .collect();
            if merged.has_class("cell-lines--horizontal") {
                vec![parts.join(" ")]
            } else {
                parts
            }
        }
        None => cell.lines(),
    };
    lines.dedup();
    lines.join("\n")
}

/// A number, optionally with a currency symbol or ISO code and a percent sign.
fn looks_numeric(value: &str) -> bool {
    let is_code = |word: &str| word.len() == 3 && word.chars().all(|c| c.is_ascii_uppercase());
    let mut value = value.trim().trim_end_matches('%').trim_end();
    if let Some((first, rest)) = value.split_once(' ') {
        if is_code(first) {
            value = rest;
        }
    }
    if let Some((rest, last)) = value.rsplit_once(' ') {
        if is_code(last) {
            value = rest;
        }
    }
    let symbol = |c: char| !c.is_alphanumeric() && c != '-';
    let value = value.trim_start_matches(symbol);
    let value = value
        .strip_prefix('-')
        .unwrap_or(value)
        .trim_start_matches(symbol);
    value.chars().any(|c| c.is_ascii_digit())
        && value
            .chars()
            .all(|c| c.is_ascii_digit() || matches!(c, ',' | '.' | ' '))
}

/// Layout tables (such as the builder's repeating frame) have no own header cells.
fn is_data_table(element: &Element) -> bool {
    if element.tag != "table" {
        return false;
    }
    let mut rows = Vec::new();
    element.all("tr", &mut rows);
    rows.iter()
        .any(|row| row.elements().any(|cell| cell.tag == "th"))
}

fn table_blocks(table: &Element, blocks: &mut Vec<PrintBlockViewModel>) {
    let mut rows = Vec::new();
    table.all("tr", &mut rows);
    let cells = |row: &Element, tag: &str| -> Vec<String> {
        row.elements()
            .filter(|cell| cell.tag == tag)
            .map(cell_text)
            .collect()
    };
    let headers: Vec<String> = rows
        .iter()
        .find(|row| row.elements().any(|cell| cell.tag == "th"))
        .map(|row| cells(row, "th"))
        .unwrap_or_default();
    let body: Vec<Vec<String>> = rows
        .iter()
        .map(|row| cells(row, "td"))
        .filter(|row| row.iter().any(|cell| !cell.is_empty()))
        .collect();
    let width = body
        .iter()
        .map(Vec::len)
        .chain([headers.len()])
        .max()
        .unwrap_or(0);
    if width == 0 {
        return;
    }
    let header = |column: usize| headers.get(column).map(String::as_str).unwrap_or_default();
    let value = |row: &Vec<String>, column: usize| row.get(column).cloned().unwrap_or_default();

    let index = (0..width).find(|column| {
        matches!(header(*column), "No" | "No." | "Sr" | "Sr." | "#")
    });
    let numeric: Vec<usize> = (0..width)
        .filter(|column| Some(*column) != index)
        .filter(|column| {
            let known = matches!(
                header(*column),
                "Quantity" | "Qty" | "Rate" | "Amount" | "Total" | "Net Rate" | "Net Amount"
            );
            let mut filled = body
                .iter()
                .map(|row| value(row, *column))
                .filter(|cell| !cell.is_empty())
                .peekable();
            known || (filled.peek().is_some() && filled.all(|cell| looks_numeric(&cell)))
        })
        .collect();
    let has_quantity = numeric
        .iter()
        .any(|column| matches!(header(*column), "Quantity" | "Qty"));
    let texts: Vec<usize> = (0..width)
        .filter(|column| Some(*column) != index && !numeric.contains(column))
        .filter(|column| !(has_quantity && header(*column) == "UOM"))
        .collect();
    let main = texts.first().copied();
    let shown = &numeric[numeric.len().saturating_sub(4)..];
    let others: Vec<usize> = texts
        .iter()
        .skip(1)
        .chain(&numeric[..numeric.len() - shown.len()])
        .copied()
        .collect();

    let block = |kind: &str, read: &dyn Fn(usize) -> String| {
        // A used column keeps its width even when this cell is empty.
        let keep = |text: String| if text.is_empty() { " ".to_owned() } else { text };
        let slot = |position: usize| {
            shown
                .get(position)
                .map(|column| keep(read(*column)))
                .unwrap_or_default()
        };
        let joined = others
            .iter()
            .map(|column| read(*column))
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        PrintBlockViewModel {
            kind: kind.to_owned(),
            label: index.map(|column| keep(read(column))).unwrap_or_default(),
            text: main.map(|column| read(column)).unwrap_or_default(),
            secondary: if others.is_empty() {
                String::new()
            } else {
                keep(joined)
            },
            col1: slot(0),
            col2: slot(1),
            col3: slot(2),
            col4: slot(3),
        }
    };
    if !headers.is_empty() {
        blocks.push(block("table-header", &|column| header(column).to_owned()));
    }
    for row in &body {
        blocks.push(block("table-row", &|column| value(row, column)));
    }
}

fn letterhead_block(element: &Element) -> Option<PrintBlockViewModel> {
    let part = |class: &str| {
        element
            .find_class(class)
            .map(|found| found.lines().join("\n"))
            .unwrap_or_default()
    };
    let block = PrintBlockViewModel {
        kind: "letterhead".to_owned(),
        text: part("company-name"),
        label: part("company-address"),
        secondary: part("invoice-title"),
        col1: part("invoice-number"),
        col2: part("other-details"),
        ..PrintBlockViewModel::default()
    };
    (!block.text.is_empty() || !block.secondary.is_empty()).then_some(block)
}

fn walk(element: &Element, blocks: &mut Vec<PrintBlockViewModel>) {
    if element.hidden() {
        return;
    }
    if element.has_class("letter-head") || element.has_class("letterhead-container") {
        if let Some(block) = letterhead_block(element) {
            blocks.push(block);
            return;
        }
    }
    if element.has_class("print-heading") {
        if let Some(title) = element.find_tag("h2").or_else(|| element.find_tag("h1")) {
            let mut lines = title.lines().into_iter();
            let mut block = PrintBlockViewModel::new("heading", lines.next().unwrap_or_default());
            block.secondary = lines.collect::<Vec<_>>().join(" ");
            blocks.push(block);
            return;
        }
    }
    if is_data_table(element) {
        table_blocks(element, blocks);
        return;
    }
    let columns: Vec<&Element> = element.elements().filter(|child| is_column(child)).collect();
    if !columns.is_empty() {
        if columns.iter().any(|column| column.find_tag("table").is_some()) {
            columns.iter().for_each(|column| walk(column, blocks));
        } else {
            section_rows(&columns, blocks);
        }
        return;
    }
    if element.tag == "hr" {
        blocks.push(PrintBlockViewModel::new("divider", ""));
        return;
    }
    if element.has_class("data-field") || element.has_class("field") {
        section_rows(&[element], blocks);
        return;
    }
    if matches!(element.tag.as_str(), "h1" | "h2" | "h3" | "h4") {
        let text = element.text();
        if !text.is_empty() {
            blocks.push(PrintBlockViewModel::new("subheading", text));
        }
        return;
    }
    if element.find(&|child| child.is_block()).is_none() && element.is_block() {
        for line in element.lines() {
            blocks.push(PrintBlockViewModel::new("paragraph", line));
        }
        return;
    }
    for node in &element.children {
        match node {
            Node::Element(child) => walk(child, blocks),
            Node::Text(text) => {
                let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
                if !text.is_empty() {
                    blocks.push(PrintBlockViewModel::new("paragraph", text));
                }
            }
        }
    }
}

/// Page rows for a preview document (a full page or an HTML fragment).
pub fn parse_print_html_to_blocks(html: &str) -> Vec<PrintBlockViewModel> {
    let mut blocks = Vec::new();
    walk(&parse_html(html), &mut blocks);
    blocks
}

#[cfg(test)]
mod tests {
    use super::*;

    const BUILDER: &str = r#"<html><head><title>x</title><style>.a{content:"<div>"}</style></head><body>
<table class="print-repeating-frame"><thead><tr><td><div class="letter-head"><table class="letterhead-container"><tbody><tr>
<td class="logo-address"><div class="company-name">Khit Me Distribution</div><div class="company-address"> </div></td>
<td><div style="height: 90px"><div class="invoice-title">Sales Invoice</div><div class="invoice-number">ACC-1</div></div></td></tr></tbody></table></div></td></tr></thead>
<tbody><tr><td>
<div class="section"><div class="section-columns row"><div class="column col" style="flex: 53"><div class="custom-html"><div><div>Billed To</div></div></div>
<div class="field left-right" style="font-weight: bold;"><div class="value">Customer 6</div></div></div>
<div class="column col"><div class="field" style="font-weight: bold;"><div class="label">Credit Note</div><div class="value">ACC-1</div></div>
<div class="field"><div class="label">Posting Date</div><div class="value">2026-11-26</div></div></div></div></div>
<div class="section"><div class="section-columns row"><div class="column col"><div class="child-table"><table class="table"><thead><tr>
<th>No</th><th>Item</th><th>Code</th><th>Quantity</th><th>Rate</th><th>Amount</th></tr></thead><tbody><tr>
<td>1</td><td><div class="cell-merged"><div class="cell-lines"><div class="cell-line">Beer &amp; Co</div><div class="cell-line"><div class='ql-snow'>Beer &amp; Co</div></div></div></div></td>
<td>KM-00001</td><td><div class="cell-merged"><div class="cell-lines cell-lines--horizontal"><div class="cell-line">Nos</div><div class="cell-line">-1</div></div></div></td>
<td>$ 38.09</td><td>$ -38.09</td></tr></tbody><tfoot><tr><td></td></tr></tfoot></table></div></div></div></div>
<div class="section"><div class="section-columns row"><div class="column col"></div><div class="column col"><div class="field" style="font-weight:700;"><div class="label">Grand Total</div><div class="value">$ -38.09</div></div></div></div></div>
</td></tr></tbody></table></body></html>"#;

    #[test]
    fn lays_out_a_builder_format() {
        let blocks = parse_print_html_to_blocks(BUILDER);
        let kinds: Vec<&str> = blocks.iter().map(|block| block.kind.as_str()).collect();
        assert_eq!(
            kinds,
            ["letterhead", "split", "split", "table-header", "table-row", "split"]
        );
        assert_eq!(blocks[0].text, "Khit Me Distribution");
        assert_eq!(blocks[0].secondary, "Sales Invoice");
        assert_eq!((blocks[1].text.as_str(), blocks[1].secondary.as_str()), ("Billed To", "Credit Note"));
        assert_eq!((blocks[2].text.as_str(), blocks[2].col2.as_str()), ("Customer 6", "bold"));
        let row = &blocks[4];
        assert_eq!(row.label, "1");
        assert_eq!(row.text, "Beer & Co");
        assert_eq!(row.secondary, "KM-00001");
        assert_eq!([&row.col1, &row.col2, &row.col3, &row.col4], ["Nos -1", "$ 38.09", "$ -38.09", ""]);
        assert_eq!((blocks[5].text.as_str(), blocks[5].col1.as_str()), ("", "$ -38.09"));
    }

    #[test]
    fn lays_out_a_classic_format() {
        let blocks = parse_print_html_to_blocks(
            r#"<div class="print-heading"><h2><div>Sales Invoice</div><small class="sub-heading">ACC-1</small></h2></div>
<div class="row section-break"><div class="col-xs-4 column-break"><div class="row data-field"><div><label>Customer Name: </label></div><div class="value"> C6 </div></div></div>
<div class="col-xs-4 column-break"><div class="row data-field"><div><label>Is POS: </label></div><div class="value"><svg><path d="M2"></path></svg></div></div></div>
<div class="col-xs-4 column-break"></div></div>
<div class="row section-break"><div class="col-xs-12 column-break"><table class="table"><thead><tr><th>Sr</th><th>Item</th><th>Quantity</th><th>UOM</th><th>Amount</th></tr></thead>
<tbody><tr><td>1</td><td><div class="value">KM-1</div></td><td><small>Nos</small> -1</td><td>Nos</td><td>$ -38.09</td></tr></tbody></table></div></div>
<div id="footer-html" class="visible-pdf"><p class="page-number">Page 1</p></div>"#,
        );
        assert_eq!(blocks[0].kind, "heading");
        assert_eq!((blocks[0].text.as_str(), blocks[0].secondary.as_str()), ("Sales Invoice", "ACC-1"));
        assert_eq!(blocks[1].kind, "fields");
        assert_eq!((blocks[1].label.as_str(), blocks[1].text.as_str()), ("Customer Name", "C6"));
        assert_eq!(blocks[1].col1, "✓");
        assert_eq!(blocks[3].secondary, "");
        assert_eq!(blocks[3].col1, "Nos -1");
        assert_eq!(blocks[3].col2, "$ -38.09");
        assert_eq!(blocks.len(), 4);
    }

    #[test]
    fn survives_broken_markup() {
        for html in [
            "",
            "<",
            "<<<>>>",
            "</div></div>",
            "<div class='x",
            "<!-- never closed",
            "<script>",
            "a < b &broken; &#xZZ; é<br/>",
            "<table><th></table>",
            "<div =x ==\"\" é=é></div>",
        ] {
            let _ = parse_print_html_to_blocks(html);
        }
        let deep = "<div>".repeat(5_000) + "x";
        assert!(!parse_print_html_to_blocks(&deep).is_empty());
        assert!(looks_numeric("$ -38.09") && looks_numeric("USD 1,200") && looks_numeric("-1"));
        assert!(looks_numeric("-$ 5") && looks_numeric("12 %") && looks_numeric("1.200 MMK"));
        assert!(!looks_numeric("KM-00001") && !looks_numeric("Nos"));
    }
}
