#!/usr/bin/env node
//
// 注入脚本验证器 —— 改动 resources/*.js 后必须先跑这个。
//
// 用法：
//   node audit/hooktest.js          # 断言失败时退出码 1
//   bash audit/run.sh               # 同上，附带 node 版本与脚本指纹
//
// 原理：
//   用最小 DOM 桩把 resources/inject_main.js 真实 eval 一遍，脚本顶层会同步
//   执行全部 install*()，钩子随即装到桩对象上；随后直接调用这些钩子，断言
//   它对外表现的行为（传给原始 API 的参数、返回值、是否抛错）。
//
// 为什么要在意这个测试：
//   注入脚本跑在浏览器里，编译期语法检查（node --check）只能证明"能解析"，
//   证明不了"行为正确"。历史上有两处线上故障正是"看着等价、实际不等价"：
//     1) 模板字符串源码级转义残留 → 整段 <script> SyntaxError → 全页空白；
//     2) document.URL setter 自递归 → RangeError → 中断后续初始化。
//   两者都要靠真实执行才能发现。
//
// 注意：
//   本文件刻意不使用 "use strict"。被测脚本是浏览器里的经典 <script>（sloppy
//   mode），且 eval 的 var/function 声明需要在当前作用域可见（测试要调用
//   rewriteSrcset 等函数）。一旦加上 'use strict'，eval 会变成独立作用域，
//   函数将不可见，测试本身会失效。
//
const fs = require('fs');
const path = require('path');

const RES_DIR = path.join(__dirname, '..', 'resources');
const SUBJECT = path.join(RES_DIR, 'inject_main.js');
const SRC = 'https://nm.cdplus.org/https://x.com/';
const ORIGIN = 'https://x.com/';

// ---------------------------------------------------------------- DOM 桩
// 只实现被测脚本实际会碰到的成员；缺什么补什么，不要引入 jsdom 之类重量级依赖。

const openCalls = [];
const fetchCalls = [];

global.window = globalThis;
globalThis.location = new URL(SRC);
// 必须在 eval 之前装入记录器：被测脚本会把它捕获为 originalFetch
globalThis.fetch = function (...a) {
  fetchCalls.push(a);
  return 'ok';
};
globalThis.addEventListener = function () {};

class Element {
  setAttribute() {}
  getAttribute() { return null; }
  hasAttribute() { return false; }
  removeAttribute() {}
}
class HTMLElement extends Element {}
globalThis.Element = Element;
globalThis.HTMLElement = HTMLElement;

// 具体元素类置为 undefined，使钩子里的类型循环自行跳过（本测试只关心 XHR/fetch/DOM 属性）
for (const n of [
  'HTMLAnchorElement', 'HTMLScriptElement', 'HTMLImageElement', 'HTMLLinkElement',
  'HTMLIFrameElement', 'HTMLVideoElement', 'HTMLAudioElement', 'HTMLSourceElement',
  'HTMLObjectElement', 'HTMLFormElement',
]) {
  globalThis[n] = undefined;
}

class Node {}
Node.prototype.appendChild = function () {};
globalThis.Node = Node;

class XMLHttpRequest {}
XMLHttpRequest.prototype.open = function () {
  openCalls.push(Array.from(arguments));
};
globalThis.XMLHttpRequest = XMLHttpRequest;

class History {}
History.prototype.pushState = function () {};
History.prototype.replaceState = function () {};
globalThis.History = History;

globalThis.MutationObserver = class { observe() {} };
globalThis.setTimeout = () => 0;

globalThis.document = {
  location: new URL(SRC),
  addEventListener() {},
  querySelectorAll() { return []; },
  getElementsByTagName() { return []; },
  createElement() { return {}; },
  head: { appendChild() {} },
  body: {},
};

// ---------------------------------------------------------------- 加载被测脚本
let fail = 0;
let total = 0;
const check = (name, cond, extra) => {
  total++;
  console.log((cond ? 'PASS  ' : 'FAIL  ') + name + (cond ? '' : '  -> ' + extra));
  if (!cond) fail++;
};
const info = (msg) => console.log('INFO  ' + msg);

// 顶层会立即执行 8 个 install*，任一抛错即为硬故障。
// 注意：eval 必须直接写在本文件顶层作用域里（不能包进函数），否则被测脚本的
// function 声明只会落在那个函数内部，下面的 rewriteSrcset 等将不可见。
try {
  eval(fs.readFileSync(SUBJECT, 'utf8'));
  console.log('EVAL=OK  ' + path.relative(path.join(__dirname, '..'), SUBJECT));
} catch (e) {
  console.log('EVAL=FAIL  ' + (e && e.stack ? e.stack.split('\n')[0] : e));
  console.log('RESULT=FAIL');
  process.exit(1);
}

// ---------------------------------------------------------------- 断言组
// 新增断言时：紧跟对应钩子分组，函数名 + 期望行为写清楚失败时能直接定位。

// [1] XHR 改写必须真正传到原始 open
{
  const xhr = new XMLHttpRequest();
  xhr.open('GET', '/api/users', true);
  const got = openCalls[openCalls.length - 1];
  check(
    'XHR open 收到改写后的地址',
    got && got[1] === 'https://nm.cdplus.org/https://x.com/api/users',
    JSON.stringify(got),
  );
  check('XHR open 保留其余参数', got && got[0] === 'GET' && got[2] === true, JSON.stringify(got));
}

// [2] fetch 包装器必须转发 init，且不丢 Request 的属性
{
  const init = { headers: { 'X-Test': '1' }, method: 'POST' };

  fetchCalls.length = 0;
  window.fetch('/api/x', init);
  check('fetch(string, init) 的 init 被转发',
    fetchCalls[0] && fetchCalls[0][1] === init,
    JSON.stringify(fetchCalls[0] && fetchCalls[0][1]));

  fetchCalls.length = 0;
  const req = new Request('https://x.com/api/y', { method: 'POST', body: 'hi' });
  window.fetch(req, init);
  check('fetch(Request, init) 的 init 被转发',
    fetchCalls[0] && fetchCalls[0][1] === init,
    JSON.stringify(fetchCalls[0] && fetchCalls[0][1] && Object.keys(fetchCalls[0][1])));
  check('fetch(Request, init) 的地址已被改写',
    fetchCalls[0] && String(fetchCalls[0][0].url).startsWith('https://nm.cdplus.org/'),
    fetchCalls[0] && String(fetchCalls[0][0].url));
}

// [3] document.URL 门面：getter 返回原站地址，赋值不得递归
{
  check('document.URL getter 返回原站地址', document.URL === ORIGIN, document.URL);

  let err = null;
  try { document.URL = '/next'; } catch (e) { err = e; }
  check('document.URL 赋值不递归溢出', err === null,
    err && err.constructor.name + ': ' + err.message);
  check('document.URL 赋值后值未被破坏', document.URL === ORIGIN, document.URL);
}

// [4] srcset 解析：规范规定「URL 后无空白则整段视为一个 URL」，
//     因此含逗号相邻的写法是非法输入，解析结果是一个候选，不应被切成两个。
{
  const cases = [
    ['/a.png 1x, /b.png 2x', 2],
    ['/a.png 1x,/b.png 2x', 2],
    ['a.png,b.png 2x', 1],
    ['/a.png', 1],
  ];
  for (const [input, expect] of cases) {
    const out = rewriteSrcset(input);
    const n = out.split('https://nm.cdplus.org/').length - 1;
    check('srcset ' + JSON.stringify(input) + ' → ' + expect + ' 个候选', n === expect,
      '实得 ' + n + ' 个: ' + JSON.stringify(out));
  }
}

info('断言 ' + (total - fail) + '/' + total + ' 通过');
console.log('RESULT=' + (fail === 0 ? 'PASS' : 'FAIL'));
process.exit(fail === 0 ? 0 : 1);
