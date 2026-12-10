import type { Node } from "@vscode/tree-sitter-wasm";
import ts from "typescript";
import { isSyntaxLanguage, isTypeScriptFamily, languageOf } from "../lang/registry.ts";
import { loadGrammars } from "../lang/treesitter.ts";

export type RegionKind = "code" | "comment" | "string" | "text";

/** Comment and string spans of a source file as [start, end) UTF-16 offsets; everything else is code. */
interface Regions {
  /** "text" for files without a known source language: no comment/string classification. */
  kindAt(offset: number): RegionKind;
}

interface Span {
  start: number;
  end: number;
  kind: "comment" | "string";
}

function fromSpans(spans: Span[]): Regions {
  spans.sort((a, b) => a.start - b.start);
  return {
    kindAt(offset) {
      let lo = 0;
      let hi = spans.length - 1;
      while (lo <= hi) {
        const mid = (lo + hi) >> 1;
        const s = spans[mid]!;
        if (offset < s.start) hi = mid - 1;
        else if (offset >= s.end) lo = mid + 1;
        else return s.kind;
      }
      return "code";
    },
  };
}

const EXPRESSION_END = new Set<ts.SyntaxKind>([
  ts.SyntaxKind.Identifier,
  ts.SyntaxKind.CloseParenToken,
  ts.SyntaxKind.CloseBracketToken,
  ts.SyntaxKind.CloseBraceToken,
  ts.SyntaxKind.NumericLiteral,
  ts.SyntaxKind.BigIntLiteral,
  ts.SyntaxKind.StringLiteral,
  ts.SyntaxKind.NoSubstitutionTemplateLiteral,
  ts.SyntaxKind.TemplateTail,
  ts.SyntaxKind.RegularExpressionLiteral,
  ts.SyntaxKind.ThisKeyword,
  ts.SyntaxKind.SuperKeyword,
  ts.SyntaxKind.TrueKeyword,
  ts.SyntaxKind.FalseKeyword,
  ts.SyntaxKind.NullKeyword,
  ts.SyntaxKind.PlusPlusToken,
  ts.SyntaxKind.MinusMinusToken,
]);

/** TS/JS: the compiler's scanner, rescanning template continuations and regular expressions by context. */
function scriptRegions(file: string, text: string): Regions {
  const variant = /\.(tsx|jsx)$/.test(file) ? ts.LanguageVariant.JSX : ts.LanguageVariant.Standard;
  const scanner = ts.createScanner(ts.ScriptTarget.Latest, false, variant, text);
  const spans: Span[] = [];
  /** Brace depth at each open template substitution. */
  const templates: number[] = [];
  let depth = 0;
  let prev: ts.SyntaxKind = ts.SyntaxKind.Unknown;
  for (let kind = scanner.scan(); kind !== ts.SyntaxKind.EndOfFileToken; kind = scanner.scan()) {
    if (kind === ts.SyntaxKind.CloseBraceToken && templates.length > 0 && templates[templates.length - 1] === depth) {
      kind = scanner.reScanTemplateToken(false);
      if (kind === ts.SyntaxKind.TemplateTail) templates.pop();
    } else if ((kind === ts.SyntaxKind.SlashToken || kind === ts.SyntaxKind.SlashEqualsToken) && !EXPRESSION_END.has(prev)) {
      kind = scanner.reScanSlashToken();
    }
    const start = scanner.getTokenStart();
    const end = scanner.getTokenEnd();
    switch (kind) {
      case ts.SyntaxKind.SingleLineCommentTrivia:
      case ts.SyntaxKind.MultiLineCommentTrivia:
        spans.push({ start, end, kind: "comment" });
        continue;
      case ts.SyntaxKind.WhitespaceTrivia:
      case ts.SyntaxKind.NewLineTrivia:
      case ts.SyntaxKind.ShebangTrivia:
        continue;
      case ts.SyntaxKind.StringLiteral:
      case ts.SyntaxKind.NoSubstitutionTemplateLiteral:
      case ts.SyntaxKind.TemplateTail:
      case ts.SyntaxKind.TemplateMiddle:
        spans.push({ start, end, kind: "string" });
        break;
      case ts.SyntaxKind.TemplateHead:
        spans.push({ start, end, kind: "string" });
        templates.push(depth);
        break;
      case ts.SyntaxKind.OpenBraceToken:
        depth++;
        break;
      case ts.SyntaxKind.CloseBraceToken:
        depth--;
        break;
    }
    // a substitution ends a template middle with "}", which reScanTemplateToken consumed as part of the literal
    if (kind === ts.SyntaxKind.TemplateMiddle) continue;
    prev = kind;
  }
  return fromSpans(spans);
}

const STRING_NODE = /^(string|string_literal|raw_string_literal|interpreted_string_literal|char_literal|character_literal|concatenated_string|encapsed_string|heredoc|heredoc_body|text_block|verbatim_string_literal|interpolated_string_expression|template_string|system_lib_string|line_string_literal|multi_line_string_literal)$/;

/** Other languages: comment and string nodes of the tree-sitter tree (strings are not descended into). */
async function syntaxRegions(file: string, text: string): Promise<Regions> {
  const lang = languageOf(file);
  if (!isSyntaxLanguage(lang)) return { kindAt: () => "text" };
  const grammars = await loadGrammars([lang]);
  const tree = grammars.parse(lang, text);
  const spans: Span[] = [];
  try {
    const walk = (n: Node): void => {
      const kind = /comment/.test(n.type) ? "comment" : STRING_NODE.test(n.type) ? "string" : null;
      if (kind) {
        // @vscode/tree-sitter-wasm parses the JS string, so indexes are UTF-16 offsets like the scanner's
        spans.push({ start: n.startIndex, end: n.endIndex, kind });
        return;
      }
      for (const c of n.children) if (c) walk(c);
    };
    walk(tree.rootNode);
  } finally {
    tree.delete();
  }
  return fromSpans(spans);
}

/** Region classifier for a file: TS scanner for TS/JS, tree-sitter for the syntax languages, "text" otherwise. */
export async function regionsOf(file: string, text: string): Promise<Regions> {
  if (isTypeScriptFamily(languageOf(file))) return scriptRegions(file, text);
  return syntaxRegions(file, text);
}
