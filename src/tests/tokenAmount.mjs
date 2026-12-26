import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';
import React from 'react';
import { renderToStaticMarkup } from 'react-dom/server';

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const SRC_DIR = join(TEST_DIR, '..');
const SAMPLE_TOKEN_AMOUNT = 1466885780;
const SAMPLE_COMPACT_TEXT = '14.67亿';
const SAMPLE_FULL_TEXT = '1,466,885,780';
const compiledModules = new Map();

async function loadTypescript() {
  const typescript = await import('typescript').catch(() => null);
  if (!typescript) {
    throw new Error('TYPESCRIPT_REQUIRED');
  }
  return typescript;
}

function resolveTsImport(fromFile, specifier) {
  const resolved = resolve(dirname(fromFile), specifier);
  if (resolved.endsWith('.ts') || resolved.endsWith('.tsx')) {
    return resolved;
  }
  if (existsSync(`${resolved}.tsx`)) {
    return `${resolved}.tsx`;
  }
  return `${resolved}.ts`;
}

function isBareModuleSpecifier(specifier) {
  return !(
    specifier.startsWith('.') ||
    specifier.startsWith('/') ||
    specifier.startsWith('data:') ||
    specifier.startsWith('file:') ||
    specifier.startsWith('node:') ||
    specifier.startsWith('http:') ||
    specifier.startsWith('https:')
  );
}

async function resolveBareSpecifier(specifier) {
  const resolved = import.meta.resolve(specifier);
  return typeof resolved === 'string' ? resolved : await resolved;
}

async function rewriteBareImports(source) {
  const specifiers = Array.from(
    source.matchAll(/(?:from\s+|import\s*\(\s*|import\s+)(['"])([^'"]+)\1/g)
  )
    .map((match) => match[2])
    .filter(isBareModuleSpecifier);
  let rewritten = source;
  for (const specifier of new Set(specifiers)) {
    const resolvedUrl = await resolveBareSpecifier(specifier);
    rewritten = rewritten.replaceAll(`'${specifier}'`, `'${resolvedUrl}'`);
    rewritten = rewritten.replaceAll(`"${specifier}"`, `"${resolvedUrl}"`);
  }
  return rewritten;
}

async function compileTsFile(absolutePath) {
  if (compiledModules.has(absolutePath)) {
    return compiledModules.get(absolutePath);
  }
  const pending = (async () => {
    const typescript = await loadTypescript();
    let source = readFileSync(absolutePath, 'utf8');
    const specifiers = Array.from(source.matchAll(/from\s+['"](\.[^'"]+)['"]/g)).map((match) => match[1]);
    for (const specifier of specifiers) {
      const dependencyPath = resolveTsImport(absolutePath, specifier);
      const dependencyUrl = await compileTsFile(dependencyPath);
      source = source.replaceAll(`from '${specifier}'`, `from '${dependencyUrl}'`);
      source = source.replaceAll(`from "${specifier}"`, `from "${dependencyUrl}"`);
    }
    const transpiled = typescript.transpileModule(source, {
      compilerOptions: {
        module: typescript.ModuleKind.ESNext,
        target: typescript.ScriptTarget.ES2022,
        jsx: typescript.JsxEmit.ReactJSX
      },
      fileName: absolutePath
    });
    const rewrittenOutput = await rewriteBareImports(transpiled.outputText);
    return `data:text/javascript;base64,${Buffer.from(rewrittenOutput, 'utf8').toString('base64')}`;
  })();
  compiledModules.set(absolutePath, pending);
  return pending;
}

async function importTsModule(relativePath) {
  const compiledUrl = await compileTsFile(join(SRC_DIR, relativePath));
  return import(compiledUrl);
}

function readHtmlAttribute(html, name) {
  const match = html.match(new RegExp(`(?:^|\\s)${name}="([^"]*)"`));
  return match ? match[1] : null;
}

function readTextContent(html) {
  return html.replace(/<[^>]*>/g, '');
}

function countOccurrences(text, needle) {
  return text.split(needle).length - 1;
}

const tokenAmountModule = await importTsModule('renderer/components/TokenAmount.tsx');
const tokenFormat = await importTsModule('shared/formatTokenAmount.ts');

describe('TokenAmount compact rendering', () => {
  it('renders 1466885780 once as 14.67亿 without extra integer text', () => {
    assert.equal(tokenFormat.formatTokenAmount(SAMPLE_TOKEN_AMOUNT), SAMPLE_COMPACT_TEXT);
    assert.equal(tokenFormat.formatFullTokenAmount(SAMPLE_TOKEN_AMOUNT), SAMPLE_FULL_TEXT);
    const html = renderToStaticMarkup(React.createElement(tokenAmountModule.TokenAmount, { value: SAMPLE_TOKEN_AMOUNT }));
    const textContent = readTextContent(html);
    assert.equal(textContent, SAMPLE_COMPACT_TEXT);
    assert.equal(countOccurrences(textContent, SAMPLE_COMPACT_TEXT), 1);
    assert.equal(textContent.includes(SAMPLE_FULL_TEXT), false);
    assert.equal(textContent.includes('1466885780'), false);
    assert.equal(html.includes('token-amount-tooltip'), false);
    assert.equal(html.includes('token-amount-styles'), false);
    assert.equal(readHtmlAttribute(html, 'title'), SAMPLE_FULL_TEXT);
    assert.equal(readHtmlAttribute(html, 'aria-label'), `${SAMPLE_FULL_TEXT} Token`);
    assert.equal(readHtmlAttribute(html, 'tabindex'), '0');
    assert.match(html, /class="token-amount"/);
    assert.match(html, /class="token-amount-value"/);
  });

  it('keeps unknown values and 万/亿 compact units', () => {
    const unknownHtml = renderToStaticMarkup(React.createElement(tokenAmountModule.TokenAmount, { value: null }));
    assert.equal(readTextContent(unknownHtml), '—');
    assert.equal(readHtmlAttribute(unknownHtml, 'title'), '—');
    assert.equal(readHtmlAttribute(unknownHtml, 'aria-label'), 'Token 数量未知');
    const wanHtml = renderToStaticMarkup(React.createElement(tokenAmountModule.TokenAmount, { value: 15000 }));
    assert.equal(readTextContent(wanHtml), '1.5万');
    assert.equal(readHtmlAttribute(wanHtml, 'title'), '15,000');
    const yiHtml = renderToStaticMarkup(React.createElement(tokenAmountModule.TokenAmount, { value: 100000000 }));
    assert.equal(readTextContent(yiHtml), tokenFormat.formatTokenAmount(100000000));
    assert.match(readTextContent(yiHtml), /亿$/);
  });
});
