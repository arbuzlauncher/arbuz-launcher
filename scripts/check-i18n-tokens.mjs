// A translated sentence may reorder/repeat placeholders, but must not lose or invent any.
// Inspect TypeScript syntax instead of evaluating the application's generated dictionary.
import { readFileSync } from 'node:fs';
import ts from 'typescript';

const tokens = s => [...new Set(s.match(/\{[A-Za-z_][A-Za-z_0-9]*\}/g) ?? [])].sort().join(' ');
const expectedPlurals = new Map();
const problems = [];
for (const file of ['i18n.ts', 'i18n-auto.ts', 'i18n-plurals.ts']) {
  const name = `src/lib/${file}`;
  const src = ts.createSourceFile(name, readFileSync(new URL('../' + name, import.meta.url), 'utf8'), ts.ScriptTarget.Latest, true);
  function check(expected, value) {
    if (expected !== tokens(value.text) || /[\uE000-\uF8FF]/u.test(value.text)) {
      problems.push(`${name}:${src.getLineAndCharacterOfPosition(value.getStart(src)).line + 1} expected ${expected || '(no tokens)'}, got ${value.text}`);
    }
  }
  function visit(node) {
    if (ts.isPropertyAssignment(node) && ts.isStringLiteral(node.name) && ts.isStringLiteral(node.initializer)) {
      check(tokens(node.name.text), node.initializer);
    }
    if (ts.isVariableDeclaration(node) && ['PLURALS', 'PLURALS_AUTO'].includes(node.name.getText(src))) {
      for (const group of node.initializer.properties) {
        const key = group.name.text;
        const langs = group.initializer.properties;
        const reference = langs.find(item => item.name.text === 'ru') ?? langs.find(item => item.name.text === 'en');
        if (reference) expectedPlurals.set(key, tokens(reference.initializer.elements[0].text));
        if (!expectedPlurals.has(key)) throw new Error('Missing plural reference for ' + key);
        for (const lang of langs) for (const form of lang.initializer.elements) check(expectedPlurals.get(key), form);
      }
    }
    ts.forEachChild(node, visit);
  }
  visit(src);
}
if (problems.length) { console.error(problems.join('\n')); process.exitCode = 1; }
