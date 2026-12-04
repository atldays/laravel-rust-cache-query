use std::collections::BTreeSet;

use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::{Block, Expr, Stmt};

pub(crate) fn missing_blank_lines(source: &str) -> syn::Result<BTreeSet<usize>> {
    let file = syn::parse_file(source)?;

    let mut layout = Layout {
        lines: source.lines().collect(),
        insertions: BTreeSet::new(),
    };

    layout.visit_file(&file);

    Ok(layout.insertions)
}

pub(crate) fn insert_blank_lines(source: &str, insertions: &BTreeSet<usize>) -> String {
    let newline = if source.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };

    let mut formatted = String::with_capacity(source.len() + insertions.len() * newline.len());

    for (index, line) in source.split_inclusive('\n').enumerate() {
        if insertions.contains(&(index + 1)) {
            formatted.push_str(newline);
        }

        formatted.push_str(line);
    }

    formatted
}

struct Layout<'a> {
    lines: Vec<&'a str>,
    insertions: BTreeSet<usize>,
}

impl Visit<'_> for Layout<'_> {
    fn visit_block(&mut self, block: &Block) {
        for (index, window) in block.stmts.windows(2).enumerate() {
            let previous = &window[0];
            let current = &window[1];
            let last = index + 2 == block.stmts.len();

            if separates(previous, current, last) {
                self.separate(previous, current);
            }
        }

        visit::visit_block(self, block);
    }
}

impl Layout<'_> {
    fn separate(&mut self, previous: &Stmt, current: &Stmt) {
        let end = previous.span().end().line;
        let mut start = current.span().start().line;

        if end >= start {
            return;
        }

        // Keep comments on their own lines attached to the following statement.
        while start > end + 1 && self.lines[start - 2].trim_start().starts_with("//") {
            start -= 1;
        }

        if !self.lines[start - 2].trim().is_empty() {
            self.insertions.insert(start);
        }
    }
}

#[derive(PartialEq, Eq)]
enum Step {
    Binding,
    ControlFlow,
    Operation,
}

fn step(statement: &Stmt) -> Step {
    match statement {
        Stmt::Local(local)
            if local
                .init
                .as_ref()
                .is_some_and(|init| init.diverge.is_some()) =>
        {
            Step::ControlFlow
        }
        Stmt::Local(_) | Stmt::Item(_) => Step::Binding,
        Stmt::Expr(
            Expr::If(_) | Expr::Match(_) | Expr::Loop(_) | Expr::While(_) | Expr::ForLoop(_),
            _,
        ) => Step::ControlFlow,
        _ => Step::Operation,
    }
}

fn separates(previous: &Stmt, current: &Stmt, last: bool) -> bool {
    if matches!(current, Stmt::Expr(Expr::Return(_), _)) || (last && is_tail(current)) {
        return true;
    }

    let previous_step = step(previous);
    let current_step = step(current);

    previous_step != current_step
        || current_step == Step::ControlFlow
        || spans_lines(previous)
        || spans_lines(current)
}

fn is_tail(statement: &Stmt) -> bool {
    matches!(statement, Stmt::Expr(_, None))
        || matches!(statement, Stmt::Macro(mac) if mac.semi_token.is_none())
}

fn spans_lines(statement: &Stmt) -> bool {
    let span = statement.span();

    span.start().line != span.end().line
}

#[cfg(test)]
mod tests {
    use super::*;

    fn format(source: &str) -> String {
        insert_blank_lines(source, &missing_blank_lines(source).unwrap())
    }

    #[test]
    fn separates_setup_from_a_tail_expression() {
        let source = "fn run() {\n    let cached = load();\n    paginate(|| cached.get())\n}\n";
        let formatted = format(source);

        assert_eq!(
            formatted,
            "fn run() {\n    let cached = load();\n\n    paginate(|| cached.get())\n}\n"
        );

        assert!(missing_blank_lines(&formatted).unwrap().is_empty());
    }

    #[test]
    fn separates_explicit_return_with_its_comment() {
        let source = "fn run() {\n    prepare();\n    // Done\n    return;\n}\n";

        assert_eq!(
            format(source),
            "fn run() {\n    prepare();\n\n    // Done\n    return;\n}\n"
        );
    }

    #[test]
    fn leaves_single_expression_blocks_compact() {
        let source =
            "fn build() {\n    || {\n        get()\n    }\n}\nfn stop() {\n    return;\n}\n";

        assert_eq!(format(source), source);
    }
}
