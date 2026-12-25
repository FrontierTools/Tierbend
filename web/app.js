// ---------------- i18n ----------------
// 中文为源文案；英文通过 /i18n_en.json 查表/模板替换，并在 DOM 侧自动翻译新增节点与
// 关键属性（aria-label/title/placeholder 等），保证动态渲染的文案也能切换语言。
const TB_BOOT = (() => {
  try { return window.__TIERBEND_I18N__ || {}; } catch { return {}; }
})();
const tbI18n = {
  lang: TB_BOOT.language === "en" ? "en" : "zh",
  setting: TB_BOOT.setting || "auto",
  systemLocale: TB_BOOT.system_locale || "",
  exact: new Map(),
  exactNorm: new Map(),
  patterns: [],
  observer: null,
  ready: false,
};

function tbHasCjk(v) {
  return /[\u3400-\u9fff]/.test(String(v ?? ""));
}
function tbNormKey(v) {
  return String(v ?? "").replace(/\s+/g, " ").trim();
}
function tbCompilePattern(key) {
  const parts = tbNormKey(key).split(/(\{\d+\})/);
  let out = "^";
  for (const part of parts) {
    if (/^\{\d+\}$/.test(part)) out += "([\\s\\S]*?)";
    else out += part.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  }
  out += "$";
  return new RegExp(out);
}
async function tbInitI18n() {
  if (tbI18n.lang !== "en") {
    tbI18n.ready = true;
    return;
  }
  try {
    const resp = await fetch("/i18n_en.json", { cache: "no-store" });
    const dict = await resp.json();
    for (const [k, v] of Object.entries(dict || {})) {
      if (!tbHasCjk(k) || typeof v !== "string") continue;
      if (/\{\d+\}/.test(k)) {
        tbI18n.patterns.push({ key: k, re: tbCompilePattern(k), tmpl: v });
      } else {
        tbI18n.exact.set(k, v);
        tbI18n.exactNorm.set(tbNormKey(k), v);
      }
    }
    tbI18n.patterns.sort((a, b) => b.key.length - a.key.length);
  } catch (err) {
    console.warn("i18n dictionary load failed", err);
  }
  tbI18n.ready = true;
}
function tbReplaceTrimmed(raw, out) {
  const trimmed = raw.trim();
  if (!trimmed) return raw;
  const lead = raw.slice(0, raw.length - raw.trimStart().length);
  const trail = raw.slice(raw.trimEnd().length);
  return lead + out + trail;
}
function tbTranslateDepth(s, depth = 0) {
  if (tbI18n.lang !== "en") return s;
  const raw = String(s ?? "");
  if (!raw || depth > 2 || !tbHasCjk(raw)) return raw;
  const trimmed = raw.trim();
  if (tbI18n.exact.has(trimmed)) return tbReplaceTrimmed(raw, tbI18n.exact.get(trimmed));
  const norm = tbNormKey(trimmed);
  if (tbI18n.exactNorm.has(norm)) return tbReplaceTrimmed(raw, tbI18n.exactNorm.get(norm));
  for (const p of tbI18n.patterns) {
    const m = p.re.exec(norm);
    if (!m) continue;
    const out = p.tmpl.replace(/\{(\d+)\}/g, (_, idx) => tbTranslateDepth(m[Number(idx) + 1] ?? "", depth + 1));
    return tbReplaceTrimmed(raw, out);
  }
  return raw;
}
function t(s) { return tbTranslateDepth(s, 0); }
function tf(key, ...args) {
  const tmpl = t(key);
  return String(tmpl).replace(/\{(\d+)\}/g, (_, idx) => (args[Number(idx)] ?? ""));
}

const TB_ATTRS = ["aria-label", "title", "placeholder", "aria-description", "alt"];
const TB_SKIP_TAGS = new Set(["SCRIPT", "STYLE", "NOSCRIPT", "TEXTAREA"]);
function tbTranslateNode(node) {
  if (!node || tbI18n.lang !== "en") return;
  if (node.nodeType === Node.TEXT_NODE) {
    const v = node.nodeValue;
    if (!v || !tbHasCjk(v) || node.__tbLast === v) return;
    const nv = t(v);
    if (nv !== v) node.nodeValue = nv;
    node.__tbLast = nv;
    return;
  }
  if (node.nodeType !== Node.ELEMENT_NODE) return;
  if (TB_SKIP_TAGS.has(node.tagName)) return;
  if (node.__tbLastRoot === undefined) node.__tbLastRoot = 1;
  for (const attr of TB_ATTRS) {
    if (!node.hasAttribute || !node.hasAttribute(attr)) continue;
    const v = node.getAttribute(attr);
    if (!v || !tbHasCjk(v)) continue;
    const nv = t(v);
    if (nv !== v) node.setAttribute(attr, nv);
  }
  for (const child of node.childNodes) tbTranslateNode(child);
}
function tbInstallObserver() {
  if (tbI18n.lang !== "en" || tbI18n.observer) return;
  const obs = new MutationObserver((muts) => {
    for (const m of muts) {
      if (m.type === "childList") {
        for (const n of m.addedNodes) tbTranslateNode(n);
      } else if (m.type === "characterData") {
        tbTranslateNode(m.target);
      } else if (m.type === "attributes") {
        const el = m.target;
        if (!el?.getAttribute) continue;
        const v = el.getAttribute(m.attributeName);
        if (!v || !tbHasCjk(v)) continue;
        const nv = t(v);
        if (nv !== v) el.setAttribute(m.attributeName, nv);
      }
    }
  });
  obs.observe(document.documentElement, {
    childList: true,
    subtree: true,
    characterData: true,
    attributes: true,
    attributeFilter: TB_ATTRS,
  });
  tbI18n.observer = obs;
}
function tbConfirm(msg) {
  return window.confirm(t(msg));
}

const state = {
  view: "overview",
  overview: null,
  usage: null,
  quota: null,
  officialQuota: null,
  requests: null,
  config: null,
  network: null,
  agentsData: null,
  aggregations: null,
  presets: null,
  usageRange: "today",
  filters: { provider: "", model: "", app: "", ok: "" },
  metric: "cost",
  tableTab: "logs",
  selectedAccount: null,
  syncedAt: null,
  poolWindow: "monthly",
  poolAxis: "month",
  poolView: "usage",
  tierbendRange: "month",
  quotaHistory: {},
  refreshing: false,
  toastTimer: null,
  lastRefreshAt: 0,
  autoRefreshTimer: null,
  agentPending: null,
};

const VIEWS = {
  overview: "用量",
  providers: "供应商",
  aggregations: "聚合",
  agents: "Agent",
  settings: "配置",
};
const LEGACY_VIEWS = { requests: "overview" };
// 语义配色（统一规划，避免跨图冲突/跳变）：
// - 资源池单个账号：固定 8 色账号调色板，按配置顺序稳定分配（不语义化）。
// - 聚合/池整体：蓝紫渐变（Tierbend 品牌紫 #5b3df5 → #7c3aed），仅用于“聚合”身份。
// - 官方身份：单一官方色系（琥珀 #d97706 主色 / #f59e0b 柱体 / #fef3c7 底），
//   不按厂商拆分（Claude/Codex 额度卡片用同一官方色），避免与账号色/品牌色撞色。
// - 状态色（成功/警告/错误）只用于状态徽标，不用于数据系列。
// 账号色：避开官方琥珀、聚合紫、状态红与中性灰（#64748b），保证单账号色与语义色不混淆。
const POOL_GRADIENT = ["#5b3df5", "#7c3aed"];
const OFFICIAL = { bar: "#f59e0b", deep: "#d97706", text: "#b45309", soft: "#fef3c7", tint: "#fffbeb" };
const CLAUDE_SLOT_DEFAULT = "__default__";
const CLAUDE_SLOT_OFFICIAL = "__official__";
const CLAUDE_SLOT_META = [
  ["haiku", "haiku_model", "Haiku / 快速模型"],
  ["sonnet", "sonnet_model", "Sonnet"],
  ["opus", "opus_model", "Opus"],
  ["fable", "fable_model", "Fable"],
];
function claudeSlotLabel(family) {
  const o = state.agentsData?.claude_official_models?.[family] || {};
  const official = String(o.code || o.desktop || "").replace(/\[1m\]$/i, "");
  const base = { haiku: "Haiku / 快速模型", sonnet: "Sonnet", opus: "Opus", fable: "Fable" }[family] || family;
  return official ? `${base}（官方 ${official}）` : base;
}
function claudeSlotOfficialOption(family) {
  const o = state.agentsData?.claude_official_models?.[family] || {};
  const official = String(o.desktop || o.code || "").replace(/\[1m\]$/i, "");
  return official ? `官方原生模型（${official}，不映射）` : "官方原生模型（不映射）";
}
const RANGE_LABELS = { today: "当天", "7d": "近 7 天", "30d": "近 30 天", all: "全部" };
const METRICS = {
  cost: { label: "成本", fmt: (v) => fmtCost(v) },
  tokens: { label: "Tokens", fmt: (v) => fmtTokens(v) },
  requests: { label: "请求", fmt: (v) => fmtNum(v) },
};

const $ = (sel, root = document) => root.querySelector(sel);
const $$ = (sel, root = document) => Array.from(root.querySelectorAll(sel));
const viewEl = $("#view");
const COPY_ICON = `<svg viewBox="0 0 24 24" aria-hidden="true"><rect x="9" y="9" width="11" height="11" rx="2"/><path d="M5 15V6a2 2 0 0 1 2-2h9"/></svg>`;

function esc(v) {
  return String(v ?? "")
    .replaceAll("&", "&amp;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
    .replaceAll('"', "&quot;")
    .replaceAll("'", "&#039;");
}
function token() {
  try { return localStorage.getItem("tierbend-token") || ""; } catch { return ""; }
}
function saveToken(v) {
  try { if (v) localStorage.setItem("tierbend-token", v); else localStorage.removeItem("tierbend-token"); } catch { /* ignore */ }
}

async function api(path, opts = {}) {
  const headers = { ...(opts.headers || {}) };
  const t = token();
  if (t) headers["x-pool-token"] = t;
  if (opts.body && !headers["Content-Type"]) headers["Content-Type"] = "application/json";
  const resp = await fetch(path, { ...opts, headers });
  const text = await resp.text();
  let payload = null;
  if (text) {
    try { payload = JSON.parse(text); } catch { payload = text; }
  }
  if (!resp.ok) {
    const detail =
      payload?.error?.message ||
      (typeof payload === "string" ? payload.slice(0, 240) : "") ||
      resp.statusText;
    const err = new Error(detail);
    err.status = resp.status;
    throw err;
  }
  return payload;
}

function toast(msg) {
  const el = $("#toast");
  el.innerHTML = `<span>${esc(msg)}</span>`;
  el.classList.add("show");
  clearTimeout(state.toastTimer);
  state.toastTimer = setTimeout(() => el.classList.remove("show"), 2200);
}

async function copyText(text) {
  try {
    if (navigator.clipboard && window.isSecureContext) await navigator.clipboard.writeText(text);
    else {
      const ta = document.createElement("textarea");
      ta.value = text; ta.style.cssText = "position:fixed;opacity:0";
      document.body.appendChild(ta); ta.select(); document.execCommand("copy"); ta.remove();
    }
    toast("已复制");
  } catch {
    toast("复制失败");
  }
}

// ---------------- format ----------------

function fmtNum(n) { return (Number(n) || 0).toLocaleString("zh-CN", { maximumFractionDigits: 0 }); }
function fmtUnits(n) {
  const v = Number(n) || 0;
  const abs = Math.abs(v);
  if (abs >= 100) return v.toLocaleString("zh-CN", { maximumFractionDigits: 1 });
  if (abs >= 1) return v.toLocaleString("zh-CN", { maximumFractionDigits: 2 });
  if (abs === 0) return "0";
  return v.toLocaleString("zh-CN", { maximumFractionDigits: 4 });
}
function fmtTokens(n) {
  const v = Number(n) || 0;
  if (v >= 1e9) return `${(v / 1e9).toFixed(2)}B`;
  if (v >= 1e6) return `${(v / 1e6).toFixed(2)}M`;
  if (v >= 1e3) return `${(v / 1e3).toFixed(1)}K`;
  return fmtNum(v);
}
function pct(r, digits = 1) { return `${((Number(r) || 0) * 100).toFixed(digits)}%`; }
function currencySymbol() {
  return state.usage?.currency_symbol || state.overview?.pricing_currency_symbol || "$";
}
function fmtMoney(v, symbol = "$") {
  const n = Number(v) || 0;
  const abs = Math.abs(n);
  if (abs > 0 && abs < 0.01) return `${symbol}${n.toFixed(4)}`;
  return `${symbol}${n.toLocaleString("zh-CN", { minimumFractionDigits: 2, maximumFractionDigits: 2 })}`;
}
function fmtCost(v, compact = false) {
  const n = Number(v) || 0;
  const sym = currencySymbol();
  const abs = Math.abs(n);
  if (compact || abs >= 1 || abs === 0) return fmtMoney(n, sym);
  return `${sym}${n.toFixed(4)}`;
}
function fmtClock(d) {
  const p = (x) => String(x).padStart(2, "0");
  return `${p(d.getHours())}:${p(d.getMinutes())}:${p(d.getSeconds())}`;
}
function fmtReset(sec) {
  let s = Math.max(0, Math.round(Number(sec) || 0));
  if (s <= 0) return "已重置";
  const d = Math.floor(s / 86400); s %= 86400;
  const h = Math.floor(s / 3600); s %= 3600;
  const m = Math.floor(s / 60);
  if (d > 0) return `${d}天${h}时`;
  if (h > 0) return `${h}时${m}分`;
  if (m <= 0) return "<1分";
  return `${m}分`;
}
function fmtTime(ts) {
  const d = new Date(Number(ts) * 1000);
  if (Number.isNaN(d.getTime())) return "-";
  const p = (x) => String(x).padStart(2, "0");
  return `${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}:${p(d.getSeconds())}`;
}
function fmtResetDate(ts) {
  const d = new Date(Number(ts) * 1000);
  if (Number.isNaN(d.getTime())) return "—";
  const p = (x) => String(x).padStart(2, "0");
  return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}`;
}
function fmtDuration(ms) {
  const v = Number(ms) || 0;
  if (v >= 60000) return `${(v / 60000).toFixed(1)}m`;
  if (v >= 1000) return `${(v / 1000).toFixed(1)}s`;
  return `${Math.round(v)}ms`;
}
function rangeLabel(r) { return t(RANGE_LABELS[r] || r); }

function appLogoHtml(app) {
  const a = String(app || "").toLowerCase();
  if (a.includes("claude desktop")) return `<img class="app-icon" src="/logos/claude-desktop.svg" alt="">`;
  if (a.includes("claude")) return `<img class="app-icon" src="/logos/claude.svg" alt="">`;
  if (a.includes("codex")) return `<img class="app-icon" src="/logos/codex.svg" alt="">`;
  if (a.includes("openai")) return `<img class="app-icon" src="/logos/openai.svg" alt="">`;
  if (a.includes("antigravity")) return `<img class="app-icon" src="/logos/antigravity.svg" alt="">`;
  return "";
}
function appTag(app) {
  const label = app || "—";
  return `<span class="app-tag">${appLogoHtml(label)}<span>${esc(label)}</span></span>`;
}
function protocolLabel(p) {
  if (p === "anthropic") return "Anthropic";
  if (p === "responses") return "Responses";
  if (p === "openai" || p === "chat") return "OpenAI";
  return p || "-";
}

function activeAccounts() {
  const list = state.overview?.accounts || [];
  const seen = new Set();
  return list.filter((a) => {
    if (a.state === "disabled" || seen.has(a.name)) return false;
    seen.add(a.name);
    return true;
  });
}
function accountOrder() { return activeAccounts().map((a) => a.name); }
// 账号颜色按名称稳定哈希，增删账号或停用/启用其它账号时不会跳色。
// 同供应商的账号仍各有独立颜色；聚合/官方不走该调色板。
function hashHue(name) {
  // FNV-1a：相邻账号名也能得到分散色相
  let h = 2166136261 >>> 0;
  for (const ch of String(name || "")) {
    h ^= ch.charCodeAt(0);
    h = Math.imul(h, 16777619) >>> 0;
  }
  return h >>> 0;
}
// 账号色相避开官方琥珀（25~60°）、聚合紫（245~280°）与状态红（345~20°），
// 只在青绿/蓝/洋红三段取色，防止与语义色和聚合色混淆。
const ACCOUNT_HUE_RANGES = [[70, 132], [150, 240], [285, 340]];
function colorFor(name) {
  const key = String(name || "");
  const h = hashHue(key);
  const total = ACCOUNT_HUE_RANGES.reduce((n, [a, b]) => n + (b - a), 0);
  let pick = h % total;
  let hue = 214;
  for (const [a, b] of ACCOUNT_HUE_RANGES) {
    if (pick < b - a) { hue = a + pick; break; }
    pick -= b - a;
  }
  const sat = 60 + ((h >>> 8) % 4) * 4;
  const light = 44 + ((h >>> 12) % 3) * 4;
  return hslToHex(hue, sat, light);
}
function hslToHex(h, s, l) {
  s /= 100; l /= 100;
  const k = (n) => (n + h / 30) % 12;
  const a = s * Math.min(l, 1 - l);
  const f = (n) => l - a * Math.max(-1, Math.min(k(n) - 3, Math.min(9 - k(n), 1)));
  const to = (x) => Math.round(x * 255).toString(16).padStart(2, "0");
  return `#${to(f(0))}${to(f(8))}${to(f(4))}`;
}
function colorForProvider(name) {
  const acc = activeAccounts().find((a) => a.provider === name);
  return colorFor(acc?.name || name);
}
function dot(name) {
  return `<span class="legend-dot" style="background:${colorFor(name)}"></span>`;
}
function stateLabel(s) {
  return { idle: "空闲", working: "工作中", busy: "并发已满", overflow: "并发溢出", cooldown: "冷却中", disabled: "已停用" }[s] || s || "-";
}
function stateCls(s) {
  if (s === "idle" || s === "working") return "good";
  if (s === "busy" || s === "overflow") return "info";
  if (s === "cooldown") return "warn";
  if (s === "disabled") return "bad";
  return "neutral";
}
function zoneLabel(z) {
  return { normal: "正常", hard: "硬保留", free: "免费" }[z] || z || "-";
}
function zoneCls(z) {
  if (z === "normal") return "good";
  if (z === "hard") return "bad";
  return "info";
}
function copyBtn(text) {
  return `<button class="icon-btn" type="button" data-copy="${esc(text)}" aria-label="复制" title="复制">${COPY_ICON}</button>`;
}
function bar(width, color, title = "") {
  const w = Math.min(100, Math.max(0, Number(width) || 0));
  return `<div class="bar" title="${esc(title)}"><span class="bar-fill" style="inline-size:${w.toFixed(1)}%;background:${color}"></span></div>`;
}

// ---------------- quota / progress ----------------

const POOL_WINDOWS = [
  { id: "monthly", label: "月度" },
  { id: "weekly", label: "周度" },
  { id: "5h", label: "5小时" },
];
const POOL_AXES = [
  { id: "5h", label: "5小时" },
  { id: "day", label: "日" },
  { id: "week", label: "周" },
  { id: "month", label: "月" },
];
const TIERBEND_RANGES = [
  { id: "5h", label: "5小时" },
  { id: "day", label: "日" },
  { id: "week", label: "周" },
  { id: "month", label: "月" },
];
const WINDOW_TYPICAL_PER_HOUR = {
  monthly: 100 / (30 * 24),
  weekly: 100 / (7 * 24),
  "5h": 20,
};

function windowKind(w) {
  const key = String(w?.key || "").toLowerCase();
  if (key === "monthly" || key === "month") return "monthly";
  if (key === "weekly" || key === "week") return "weekly";
  if (key === "rolling" || key === "5h") return "5h";
  const period = Number(w?.period_seconds) || 0;
  if (period <= 0) return "";
  if (period <= 6 * 3600) return "5h";
  if (period <= 8 * 86400) return "weekly";
  if (period <= 32 * 86400) return "monthly";
  return "";
}

function findWindow(account, kind) {
  const list = account?.windows || [];
  return list.find((w) => windowKind(w) === kind) || null;
}

function remainingPct(w) {
  if (!w || w.display === "balance") return null;
  const used = Math.min(100, Math.max(0, Number(w.percent) || 0));
  return 100 - used;
}

function elapsedSeconds(w, nowSec = Date.now() / 1000) {
  const period = Number(w?.period_seconds) || 0;
  if (period <= 0) return null;
  let resetAt = Number(w?.reset_at);
  if (!Number.isFinite(resetAt) || resetAt <= 0) {
    const resetIn = Number(w?.reset_in_seconds);
    if (Number.isFinite(resetIn) && resetIn >= 0) resetAt = nowSec + resetIn;
  }
  if (Number.isFinite(resetAt) && resetAt > 0) {
    const remaining = Math.min(period, Math.max(0, resetAt - nowSec));
    return Math.max(60, period - remaining);
  }
  return period;
}

function timeProgressPct(w) {
  const period = Number(w?.period_seconds) || 0;
  if (period <= 0) return null;
  const elapsed = elapsedSeconds(w);
  if (elapsed == null) return null;
  return Math.min(100, Math.max(0, elapsed / period * 100));
}

function fmtRate(v) {
  const n = Number(v) || 0;
  if (n >= 100) return n.toFixed(0);
  if (n >= 10) return n.toFixed(1);
  return n.toFixed(2);
}

function fmtUpdatedAgo(ts) {
  if (!ts) return "刚刚更新";
  const sec = Math.max(0, Math.round(Date.now() / 1000 - Number(ts)));
  if (sec < 60) return "刚刚更新";
  if (sec < 3600) return `${Math.floor(sec / 60)} 分钟前更新`;
  if (sec < 86400) return `${Math.floor(sec / 3600)} 小时前更新`;
  return `${Math.floor(sec / 86400)} 天前更新`;
}

function paceText(usedPct, timePct) {
  const diff = usedPct - timePct;
  const abs = Math.abs(diff);
  if (abs < 1) return "与时间进度持平";
  if (diff > 0) {
    const tail = diff >= 20 ? "，消耗极快" : diff >= 8 ? "，消耗偏快" : "";
    return `超出进度 ${abs.toFixed(0)}%${tail}`;
  }
  const tail = abs >= 20 ? "，消耗很慢" : "";
  return `低于进度 ${abs.toFixed(0)}%${tail}`;
}

function windowTypicalPerHour(kind) {
  return WINDOW_TYPICAL_PER_HOUR[kind] ?? WINDOW_TYPICAL_PER_HOUR.monthly;
}

function activeWindowCount(kind) {
  const accounts = (state.quota?.accounts || []).filter((a) => a.state !== "disabled");
  return accounts.filter((a) => {
    const w = findWindow(a, kind);
    return w && w.display !== "balance";
  }).length;
}

function fmtAxisPct(v) {
  const n = Number(v) || 0;
  if (n === 0) return "0%";
  if (n >= 10) return `${n.toFixed(1).replace(/\.0$/, "")}%`;
  if (n >= 1) return `${n.toFixed(1)}%`;
  return `${n.toFixed(2)}%`;
}

function fmtBucketLabel(ts, rangeSeconds) {
  const d = new Date(Number(ts) * 1000);
  if (Number.isNaN(d.getTime())) return "";
  const p = (x) => String(x).padStart(2, "0");
  if (rangeSeconds <= 86400) return `${p(d.getHours())}:${p(d.getMinutes())}`;
  return `${p(d.getMonth() + 1)}-${p(d.getDate())}`;
}

function roundedTopBarPath(x, y, w, baseY, rTop = 4) {
  const r = Math.min(rTop, w / 2, Math.max(0, baseY - y));
  const y0 = Math.min(y, baseY);
  return `M ${x.toFixed(2)} ${baseY.toFixed(2)} L ${x.toFixed(2)} ${(y0 + r).toFixed(2)} Q ${x.toFixed(2)} ${y0.toFixed(2)} ${(x + r).toFixed(2)} ${y0.toFixed(2)} L ${(x + w - r).toFixed(2)} ${y0.toFixed(2)} Q ${(x + w).toFixed(2)} ${y0.toFixed(2)} ${(x + w).toFixed(2)} ${(y0 + r).toFixed(2)} L ${(x + w).toFixed(2)} ${baseY.toFixed(2)} Z`;
}

const POOL_VIEWS = [
  { id: "usage", label: "资源池用量" },
  { id: "progress", label: "资源池进度" },
];

function xLabelIndices(count, slot) {
  const out = new Set();
  if (count <= 0) return out;
  const step = Math.max(1, Math.min(count > 1 ? count - 1 : 1, Math.ceil(70 / Math.max(1, slot))));
  for (let i = 0; i < count; i += step) out.add(i);
  const last = count - 1;
  if (!out.has(last)) {
    const prev = Math.max(...out);
    if (last - prev >= Math.max(1, Math.ceil(step * 0.6))) out.add(last);
    else { out.delete(prev); out.add(last); }
  }
  return out;
}

function poolChartLayout(history) {
  const bucket = Number(history.bucket_seconds) || 3600;
  const range = Number(history.range_seconds) || 24 * 3600;
  const slots = Math.max(1, Math.round(range / bucket));
  const lastEnd = Number(history.end_ts) || Math.ceil((Number(history.generated_at) || Date.now() / 1000) / bucket) * bucket;
  // 后端按最早样本桶截断时 start_ts 晚于标准窗口起点；无样本时保留完整标准窗口。
  const standardStart = lastEnd - slots * bucket;
  const startTs = Number(history.start_ts) || standardStart;
  return { bucket, range, slots, lastEnd, startTs, standardStart };
}

function poolSkeletonHistory(axis) {
  const bucket = axis === "5h" || axis === "day" ? 3600 : 86400;
  const range = { "5h": 5 * 3600, day: 86400, week: 7 * 86400, month: 30 * 86400 }[axis] || 30 * 86400;
  const now = Date.now() / 1000;
  const lastEnd = Math.ceil(now / bucket) * bucket;
  return { bucket_seconds: bucket, range_seconds: range, start_ts: lastEnd - range, end_ts: lastEnd, generated_at: now, points: [], progress: [] };
}

function poolProgressHtml() {
  const winLabel = (POOL_WINDOWS.find((w) => w.id === state.poolWindow) || POOL_WINDOWS[0]).label;
  const view = POOL_VIEWS.some((v) => v.id === state.poolView) ? state.poolView : "usage";
  const axis = view === "progress" ? "month" : state.poolAxis;
  const controls = view === "progress"
    ? ""
    : `<div class="pool-controls">
      <div class="seg-group" role="group" aria-label="时间轴">
        ${POOL_AXES.map((a) => `<button class="seg-btn ${axis === a.id ? "active" : ""}" type="button" data-pool-axis="${a.id}">${a.label}</button>`).join("")}
      </div>
    </div>`;
  const head = `<div class="pool-head">
      <select class="filter-select pool-view-select" id="pool-view-select" aria-label="资源池视图">
        ${POOL_VIEWS.map((v) => `<option value="${v.id}" ${view === v.id ? "selected" : ""}>${v.label}</option>`).join("")}
      </select>
      ${controls}
    </div>`;
  const key = `${state.poolWindow}:${axis}`;
  const history = state.quotaHistory?.[key];
  if (!history) {
    const skeleton = poolSkeletonHistory(axis);
    const frame = view === "progress"
      ? poolProgressChartHtml(skeleton, true)
      : poolUsageChartHtml(skeleton, winLabel, true);
    return `<div class="pool-progress">${head}${frame}</div>`;
  }
  if (history.error) {
    return `<div class="pool-progress">${head}<div class="pool-empty">额度历史读取失败：${esc(history.error)}</div></div>`;
  }
  if (view === "progress") return `<div class="pool-progress">${head}${poolProgressChartHtml(history)}</div>`;
  return `<div class="pool-progress">${head}${poolUsageChartHtml(history, winLabel)}</div>`;
}

function poolUsageChartHtml(history, winLabel, placeholder = false) {
  const { bucket, slots, startTs } = poolChartLayout(history);
  let points = history.points || [];
  if (!points.length) {
    points = Array.from({ length: slots }, (_, i) => ({ ts: startTs + i * bucket, total: 0, accounts: [] }));
  }
  const indexed = points.map((p, i) => ({
    p,
    i,
    idx: Math.max(0, Math.min(slots - 1, Math.round((Number(p.ts) - startTs) / bucket))),
  }));
  const hasData = points.some((p) => Number(p.total) > 0);
  const W = 720, H = 176, L = 46, R = 16, T = 20, B = 34;
  const plotW = W - L - R, plotH = H - T - B, baseY = T + plotH;
  // 纵轴自适应：中位（半程刻度）默认 = 该窗口典型消耗速率 × 时间桶时长 × 套餐数量
  const bucketHours = bucket / 3600;
  const apiCount = Math.max(1, activeWindowCount(state.poolWindow) || points.reduce((m, p) => Math.max(m, (p.accounts || []).length), 1));
  const typicalMedian = windowTypicalPerHour(state.poolWindow) * bucketHours * apiCount;
  const maxTotal = Math.max(0, ...points.map((p) => Number(p.total) || 0));
  const yMax = Math.max(typicalMedian * 2, maxTotal * 1.08, 0.1);
  const y = (v) => baseY - (Math.max(0, Math.min(yMax, v)) / yMax) * plotH;
  const grid = [0, yMax / 2, yMax].map((v) => {
    const yy = y(v);
    return `<line class="pool-grid" x1="${L}" y1="${yy.toFixed(1)}" x2="${W - R}" y2="${yy.toFixed(1)}"/><text class="pool-axis" x="${L - 6}" y="${(yy + 3.5).toFixed(1)}" text-anchor="end">${fmtAxisPct(v)}</text>`;
  }).join("");
  // 槽位与柱间距按标准窗口（月 30 / 周 7 / 日 24 / 5小时 5）固定，数据自最早桶靠左排布。
  const slot = plotW / Math.max(1, slots);
  const barW = Math.min(8, Math.max(3, slot * 0.42));
  let tracks = "", bars = "", labels = "", defs = "";
  for (let i = 0; i < slots; i++) {
    const cx = L + slot * (i + 0.5);
    const x = cx - barW / 2;
    tracks += `<rect class="pool-slot-track" x="${(x - 0.5).toFixed(2)}" y="${T}" width="${(barW + 1).toFixed(2)}" height="${plotH}" rx="${((barW + 1) / 2).toFixed(2)}"/>`;
  }
  const labelIdxs = xLabelIndices(indexed.length, slot);
  const usageAccNames = ((state.quota?.accounts || [])
    .filter((a) => a.state !== "disabled")
    .map((a) => a.name));
  indexed.forEach(({ p, i, idx }) => {
    const cx = L + slot * (idx + 0.5);
    const x = cx - barW / 2;
    const total = Number(p.total) || 0;
    if (total > 0) {
      const yy = y(total);
      const h = baseY - yy;
      const path = roundedTopBarPath(x, yy, barW, baseY, barW / 2);
      const clipId = `pool-clip-${String(state.poolWindow).replace(/[^a-zA-Z0-9_-]/g, "_")}-${String(state.poolAxis).replace(/[^a-zA-Z0-9_-]/g, "_")}-${i}`;
      defs += `<clipPath id="${clipId}"><path d="${path}"/></clipPath>`;
      let accY = yy;
      const segs = (p.accounts || []).map((acc) => {
        const consumed = Math.max(0, Number(acc.consumed) || 0);
        const segH = h * consumed / total;
        const seg = segH > 0 ? `<rect x="${x.toFixed(2)}" y="${accY.toFixed(2)}" width="${barW.toFixed(2)}" height="${(segH + 0.3).toFixed(2)}" fill="${colorFor(acc.name)}"/>` : "";
        accY += segH;
        return seg;
      }).join("");
      const consumedMap = new Map((p.accounts || []).map((acc) => [acc.name, Math.max(0, Number(acc.consumed) || 0)]));
      const names = usageAccNames.length
        ? usageAccNames
        : [...consumedMap.keys()];
      // 把其它有消耗但不在当前启用列表里的账号补在末尾
      for (const n of consumedMap.keys()) if (!names.includes(n)) names.push(n);
      const tipRows = names.map((name) => ({
        name,
        consumed: consumedMap.get(name) || 0,
      }));
      const tipPayload = JSON.stringify({
        label: fmtBucketLabel(p.ts, history.range_seconds),
        total,
        rows: tipRows,
      });
      bars += `<g class="pool-bar" data-pool-tip="${esc(tipPayload)}"><g class="pool-bar-segs" clip-path="url(#${clipId})">${segs}</g></g>`;
    }
    if (labelIdxs.has(idx)) {
      labels += `<text class="pool-x-label" x="${cx.toFixed(1)}" y="${H - 10}" text-anchor="middle">${esc(fmtBucketLabel(p.ts, history.range_seconds))}</text>`;
    }
  });
  const emptyLabel = hasData || placeholder ? "" : `<text class="pool-empty-label" x="${(L + plotW / 2).toFixed(1)}" y="${(T + plotH / 2 + 4).toFixed(1)}" text-anchor="middle">暂无消耗记录</text>`;
  return `<div class="pool-chart-wrap">
      <svg class="pool-chart" viewBox="0 0 ${W} ${H}" role="img" aria-label="资源池用量 · ${winLabel}每日消耗百分比">
        <defs>${defs}</defs>
        ${grid}${tracks}${bars}${emptyLabel}${labels}
      </svg>
    </div>`;
}

function fmtCnDate(ts) {
  const d = new Date(Number(ts) * 1000);
  if (Number.isNaN(d.getTime())) return "—";
  return `${d.getMonth() + 1}月${d.getDate()}日`;
}

function fmtCnDateTime(ts) {
  const d = new Date(Number(ts) * 1000);
  if (Number.isNaN(d.getTime())) return "—";
  const p = (x) => String(x).padStart(2, "0");
  return `${d.getMonth() + 1}月${d.getDate()}日 ${p(d.getHours())}:${p(d.getMinutes())}`;
}

function poolProgressChartHtml(history, placeholder = false) {
  const winLabel = (POOL_WINDOWS.find((w) => w.id === state.poolWindow) || POOL_WINDOWS[0]).label;
  const pc = history?.progress_chart;
  const W = 720, H = 214, L = 48, R = 76, T = 14, B = 30;
  const plotW = W - L - R, plotH = H - T - B, baseY = T + plotH;
  const emptyFrame = (text) => {
    const grid = [0, 100, 200].map((v) => {
      const yy = baseY - (v / 200) * plotH;
      return `<line class="pool-grid" x1="${L}" y1="${yy.toFixed(1)}" x2="${W - R}" y2="${yy.toFixed(1)}"/><text class="pool-axis" x="${L - 6}" y="${(yy + 3.5).toFixed(1)}" text-anchor="end">${v}%</text>`;
    }).join("");
    return `<div class="pool-chart-wrap"><svg class="pool-chart pool-progress-chart" viewBox="0 0 ${W} ${H}" role="img" aria-label="资源池进度">${grid}${text ? `<text class="pool-empty-label" x="${((L + W - R) / 2).toFixed(1)}" y="${((T + baseY) / 2 + 4).toFixed(1)}" text-anchor="middle">${esc(text)}</text>` : ""}</svg></div>`;
  };
  if (!pc || !Array.isArray(pc.history) || !pc.history.length) {
    return placeholder ? emptyFrame("") : emptyFrame("当前时间范围内暂无用量样本");
  }
  const hist = pc.history.filter((p) => Number.isFinite(Number(p.ts)) && Number.isFinite(Number(p.progress_pct)));
  const fcst = (pc.forecast || []).filter((p) => Number.isFinite(Number(p.ts)) && Number.isFinite(Number(p.progress_pct)));
  if (!hist.length) return placeholder ? emptyFrame("") : emptyFrame("当前时间范围内暂无进度样本");
  const startTs = Number(pc.start_ts) || Number(hist[0]?.ts) || 0;
  const endTs = Math.max(Number(pc.end_ts) || 0, Number(hist[hist.length - 1]?.ts) || 0, Number(fcst[fcst.length - 1]?.ts) || 0);
  const span = Math.max(1, endTs - startTs);
  const x = (ts) => L + ((Math.max(startTs, Math.min(endTs, ts)) - startTs) / span) * plotW;
  const allValues = [...hist.map((p) => Number(p.progress_pct)), ...fcst.map((p) => Number(p.progress_pct)), 100];
  const peak = Math.max(100, ...allValues.filter(Number.isFinite));
  const step = peak <= 150 ? 50 : 100;
  const yMax = Math.max(step, Math.ceil((peak * 1.04) / step) * step);
  const y = (v) => baseY - (Math.max(0, Math.min(yMax, v)) / yMax) * plotH;

  const ticks = [];
  for (let v = 0; v <= yMax + 0.001; v += step) ticks.push(v);
  const grid = ticks.map((v) => {
    const yy = y(v);
    return `<line class="pool-grid" x1="${L}" y1="${yy.toFixed(1)}" x2="${W - R}" y2="${yy.toFixed(1)}"/><text class="pool-axis" x="${L - 6}" y="${(yy + 3.5).toFixed(1)}" text-anchor="end">${v}%</text>`;
  }).join("");

  const capY = y(100);
  const capLine = `<line class="pool-progress-cap" x1="${L}" y1="${capY.toFixed(1)}" x2="${W - R}" y2="${capY.toFixed(1)}"/>`;
  const capLabel = `<text class="pool-progress-cap-label" x="${W - R + 5}" y="${(capY + 3.5).toFixed(1)}" text-anchor="start">100%</text><text class="pool-progress-cap-sub" x="${W - R + 5}" y="${(capY + 14).toFixed(1)}" text-anchor="start">时间进度基准</text>`;

  const histD = hist.map((p, i) => `${i ? "L" : "M"} ${x(Number(p.ts)).toFixed(2)} ${y(Number(p.progress_pct)).toFixed(2)}`).join(" ");
  const histPath = `<path class="pool-progress-history" d="${histD}" fill="none"/>`;
  const lastHist = hist[hist.length - 1];
  const lastY = y(Number(lastHist.progress_pct));

  let fcstPath = "", endDot = "", endLabel = "";
  if (fcst.length > 1) {
    const pts = [{ ts: Number(lastHist.ts), progress_pct: Number(lastHist.progress_pct) }, ...fcst.map((p) => ({ ts: Number(p.ts), progress_pct: Number(p.progress_pct) }))];
    const d = pts.map((p, i) => `${i ? "L" : "M"} ${x(Number(p.ts)).toFixed(2)} ${y(Number(p.progress_pct)).toFixed(2)}`).join(" ");
    fcstPath = `<path class="pool-progress-forecast" d="${d}" fill="none"/>`;
    const endPt = pts[pts.length - 1];
    const ex = x(Number(endPt.ts));
    const ey = y(Number(endPt.progress_pct));
    endDot = `<circle class="pool-progress-end-dot" cx="${ex.toFixed(2)}" cy="${ey.toFixed(2)}" r="3.2"/>`;
    endLabel = `<text class="pool-progress-end-label" x="${(ex + 6).toFixed(1)}" y="${(ey + 3.5).toFixed(1)}" text-anchor="start">${Math.round(Number(endPt.progress_pct))}%</text>`;
  }

  const nowTs = Number(pc.generated_at) || Number(lastHist.ts);
  const nowX = x(nowTs);
  const todayMark = `<line class="pool-progress-now-line" x1="${nowX.toFixed(1)}" y1="${T + 2}" x2="${nowX.toFixed(1)}" y2="${baseY}"/><circle class="pool-progress-now-dot" cx="${nowX.toFixed(2)}" cy="${lastY.toFixed(2)}" r="3.6"/>`;
  const progressPct = pc.progress_pct != null && Number.isFinite(Number(pc.progress_pct)) ? Number(pc.progress_pct) : null;
  const nowLabelText = progressPct != null ? `当前进度 ${progressPct.toFixed(1)}%` : `当前进度 —`;
  const nowAnchor = nowX > W - R - 12 ? "end" : "start";
  const nowLabelX = nowAnchor === "end" ? nowX - 8 : nowX + 8;
  const nowLabelY = Math.max(T + 12, lastY - 10);
  const nowLabel = `<text class="pool-progress-now-label" x="${nowLabelX.toFixed(1)}" y="${nowLabelY.toFixed(1)}" text-anchor="${nowAnchor}">${esc(nowLabelText)}</text>`;

  const candidates = [{ ts: startTs, text: fmtCnDate(startTs) }];
  const depTs = pc.depletion_at != null ? Number(pc.depletion_at) : null;
  if (depTs && depTs > nowTs && depTs < endTs - 3600) candidates.push({ ts: depTs, text: `${fmtCnDate(depTs)} 达上限` });
  candidates.push({ ts: nowTs, text: fmtCnDate(nowTs) });
  candidates.push({ ts: endTs, text: fmtCnDate(endTs) });
  candidates.sort((a, b) => a.ts - b.ts);
  let lastLabelX = -999;
  const xLabels = candidates.map((c) => {
    const cx = x(c.ts);
    if (cx - lastLabelX < 64) return "";
    lastLabelX = cx;
    return `<text class="pool-x-label" x="${cx.toFixed(1)}" y="${H - 8}" text-anchor="middle">${esc(c.text)}</text>`;
  }).join("");

  const usedPct = Number(pc.used_pct) || 0;
  const daily = pc.daily_pct != null ? Number(pc.daily_pct) : null;
  const hasDaily = daily != null && Number.isFinite(daily);
  const renewalTs = pc.next_renewal_at != null ? Number(pc.next_renewal_at) : null;
  const renewalTxt = renewalTs ? `${fmtCnDate(renewalTs)} 续费` : "续费日未知";
  const depletionTs = pc.depletion_at != null ? Number(pc.depletion_at) : null;
  let paceTxt = state.poolWindow === "5h" ? "5 小时窗口周期较短，不做线性预测" : "样本不足，暂无预测";
  if (state.poolWindow !== "5h" && hasDaily) {
    if (!depletionTs || (renewalTs && depletionTs >= renewalTs)) {
      paceTxt = "按当前速度，续费前不会达到上限";
    } else {
      paceTxt = `按当前速度，将于 ${fmtCnDate(depletionTs)} 达到上限`;
    }
  }
  const accNames = (pc.accounts || []).map((a) => a.name).join(" / ");
  const head = `<div class="pool-progress-head">
      <div class="pool-progress-title">${esc(winLabel)}额度已用 <strong>${usedPct.toFixed(1)}%</strong>${progressPct != null ? ` · 进度 <strong>${progressPct.toFixed(1)}%</strong>` : ""}</div>
      <div class="pool-progress-sub">${esc(accNames || "资源池")} 用量 · ${esc(renewalTxt)} · ${esc(paceTxt)}</div>
    </div>`;

  const legend = `<div class="pool-progress-foot">
      <span class="pool-progress-daily">近期日均 ${hasDaily ? `${daily.toFixed(1)}%` : "—"}</span>
      <span class="pool-progress-legend">
        <span><i class="pdot hist"></i>进度</span>
        <span><i class="pdot fcst"></i>预测</span>
        <span><i class="pdot cap"></i>100% 时间进度</span>
      </span>
    </div>`;

  const signedPct = (v) => `${v >= 0 ? "+" : "−"}${Math.abs(v).toFixed(0)}%`;
  const accRows = (pc.accounts || []).map((a) => {
    const used = Number(a.used_pct) || 0;
    const d = a.daily_pct != null ? Number(a.daily_pct) : null;
    const proj = a.projected_at_reset_pct != null ? Math.min(100, Number(a.projected_at_reset_pct)) : null;
    const hit = a.hit_cap_at != null ? Number(a.hit_cap_at) : null;
    const excess = a.excess_pct != null && Number.isFinite(Number(a.excess_pct)) ? Number(a.excess_pct) : null;
    const over = (excess != null && excess > 1) || hit != null;
    const resetTxt = a.reset_at != null ? `${fmtCnDate(Number(a.reset_at))} 重置` : "—";
    const projTxt = proj != null ? `${proj.toFixed(0)}%` : "—";
    const hitTxt = hit != null ? `${fmtCnDate(hit)} 达上限` : (proj != null ? "续费前不会用尽" : "—");
    return `<div class="pool-acc-row ${over ? "over" : ""}">
        <span class="pool-acc-name"><i class="pdot acc" style="background:${colorFor(a.name)}"></i>${esc(a.name)}</span>
        <span class="pool-acc-used">已用 <strong>${used.toFixed(1)}%</strong>${excess != null ? `<span class="pool-acc-excess">${esc(excess >= 0 ? `超出进度 ${signedPct(excess)}` : `低于进度 ${Math.abs(excess).toFixed(0)}%`)}</span>` : ""}</span>
        <span class="pool-acc-daily">日均 ${d != null && Number.isFinite(d) ? `${d.toFixed(1)}%` : "—"}</span>
        <span class="pool-acc-reset">${esc(resetTxt)}</span>
        <span class="pool-acc-proj">续费时预计 <strong>${esc(projTxt)}</strong></span>
        <span class="pool-acc-flag">${esc(hitTxt)}</span>
      </div>`;
  }).join("");

  return `<div class="pool-progress-wrap">
    ${head}
    <div class="pool-chart-wrap">
      <svg class="pool-chart pool-progress-chart" viewBox="0 0 ${W} ${H}" role="img" aria-label="资源池进度 · ${esc(winLabel)}额度进度与线性预测">
        ${grid}${capLine}${todayMark}${histPath}${fcstPath}${endDot}${nowLabel}${capLabel}${endLabel}${xLabels}
      </svg>
    </div>
    ${legend}
    ${accRows ? `<div class="pool-acc-list" aria-label="逐账号额度预测">${accRows}</div>` : ""}
    <div class="pool-progress-note-line">进度 = 池均已用% ÷ 池均时间进度%；预测按各账号近期日均速度外推并封顶 100%，续费前无法用尽则显示不会达到上限；5 小时窗口不做预测。</div>
  </div>`;
}

function polarPoint(cx, cy, r, deg) {
  const a = deg * Math.PI / 180;
  return [cx + r * Math.cos(a), cy + r * Math.sin(a)];
}

function arcPathD(cx, cy, r, startDeg, sweepDeg, sweepFlag = 1) {
  if (!sweepDeg) return "";
  const endDeg = startDeg + sweepDeg;
  const [x0, y0] = polarPoint(cx, cy, r, startDeg);
  const [x1, y1] = polarPoint(cx, cy, r, endDeg);
  const large = Math.abs(sweepDeg) > 180 ? 1 : 0;
  return `M ${x0.toFixed(2)} ${y0.toFixed(2)} A ${r} ${r} 0 ${large} ${sweepFlag} ${x1.toFixed(2)} ${y1.toFixed(2)}`;
}

const GAUGE_NO_LIMIT_COLOR = "#a5b4fc";

function arcTrackPath(cx, cy, r, startDeg, sweepDeg) {
  const flag = sweepDeg < 0 ? 0 : 1;
  return { flag, d: arcPathD(cx, cy, r, startDeg, sweepDeg, flag) };
}

function gaugeSvg(rem, color) {
  const rm = rem.monthly;
  const rw = rem.weekly;
  const r5 = rem.fiveH;
  const cx = 28, cy = 23, rMid = 13, rOuter = 20.5;
  const arc = (r, startDeg, sweepDeg, pct, strokeW) => {
    const { flag, d: trackD } = arcTrackPath(cx, cy, r, startDeg, sweepDeg);
    const track = `<path d="${trackD}" fill="none" stroke="#e7eaf1" stroke-width="${strokeW}" stroke-linecap="round"/>`;
    if (pct == null) {
      // 无该周期限额：用浅靛色虚线整段标识，和「额度耗尽只剩灰底轨」明显区分。
      return `${track}<path class="gauge-nolimit" d="${trackD}" fill="none" stroke="${GAUGE_NO_LIMIT_COLOR}" stroke-width="${strokeW}" stroke-linecap="round" stroke-dasharray="2.5 4.5"/>`;
    }
    const frac = Math.min(1, Math.max(0, pct / 100));
    if (frac <= 0.004) return track;
    const fillD = arcPathD(cx, cy, r, startDeg, sweepDeg * frac, flag);
    return `${track}<path d="${fillD}" fill="none" stroke="${color}" stroke-width="${strokeW}" stroke-linecap="round"/>`;
  };
  // 外层下半弧 = 月度剩余（左→右）
  const outer = arc(rOuter, 180, -180, rm == null ? null : rm, 2.8);
  // 中层上下两段弧（各 150°）：上半 = 5 小时剩余、下半 = 周度剩余，均为左→右绘制
  const upper = arc(rMid, -165, 150, r5 == null ? null : r5, 3.3);
  const lower = arc(rMid, 165, -150, rw == null ? null : rw, 3.3);
  // 内层菱形只作装饰，不再显示额度进度
  const half = 5.4;
  const diamond = `<rect x="${cx - half}" y="${cy - half}" width="${half * 2}" height="${half * 2}" rx="1.5" transform="rotate(45 ${cx} ${cy})" fill="#eef1f8" stroke="${color}" stroke-opacity="0.35" stroke-width="1"/>`;
  return `<svg class="quota-gauge" viewBox="0 0 56 56" aria-hidden="true">${outer}${upper}${lower}${diamond}</svg>`;
}

function gaugePlaceholderSvg() {
  const cx = 28, cy = 23, rMid = 13, rOuter = 20.5;
  const track = (r, startDeg, sweepDeg, w) => {
    const { d } = arcTrackPath(cx, cy, r, startDeg, sweepDeg);
    return `<path d="${d}" fill="none" stroke="#e7eaf1" stroke-width="${w}" stroke-linecap="round"/>`;
  };
  const half = 5.4;
  return `<svg class="quota-gauge" viewBox="0 0 56 56" aria-hidden="true">${track(rOuter, 180, -180, 2.8)}${track(rMid, -165, 150, 3.3)}${track(rMid, 165, -150, 3.3)}<rect x="${cx - half}" y="${cy - half}" width="${half * 2}" height="${half * 2}" rx="1.5" transform="rotate(45 ${cx} ${cy})" fill="#eef1f8" stroke="#cfd6e6" stroke-width="1"/></svg>`;
}

function quotaGaugeSvg(a) {
  const color = colorFor(a.name);
  const rem = {
    monthly: remainingPct(findWindow(a, "monthly")),
    weekly: remainingPct(findWindow(a, "weekly")),
    fiveH: remainingPct(findWindow(a, "5h")),
  };
  return gaugeSvg(rem, color);
}

function poolAggregateStats() {
  const accounts = (state.quota?.accounts || []).filter((a) => a.state !== "disabled");
  const out = { accounts: accounts.length };
  for (const kind of ["monthly", "weekly", "5h"]) {
    const vals = [];
    for (const a of accounts) {
      const w = findWindow(a, kind);
      if (!w || w.display === "balance") continue;
      vals.push(Math.min(100, Math.max(0, Number(w.percent) || 0)));
    }
    if (vals.length) {
      const used = vals.reduce((sum, v) => sum + v, 0) / vals.length;
      out[kind] = { used, remaining: 100 - used, count: vals.length };
    } else {
      out[kind] = { used: null, remaining: null, count: 0 };
    }
  }
  return out;
}

function poolAggregateHtml() {
  const agg = poolAggregateStats();
  const color = POOL_GRADIENT[0];
  const row = (label, kind) => {
    const s = agg[kind];
    if (!s || s.count === 0) return `<div class="agg-row"><span class="agg-k">${label}</span><span class="agg-v agg-muted">无数据</span></div>`;
    return `<div class="agg-row"><span class="agg-k">${label}</span><span class="agg-v"><strong>${s.used.toFixed(1)}%</strong><span class="agg-sub">${esc(tf("已用 · 剩余 {0}%", s.remaining.toFixed(1)))}</span></span></div>`;
  };
  return `<div class="quota-aggregate">
    <div class="quota-gauge-big">${gaugeSvg({ monthly: agg.monthly.remaining, weekly: agg.weekly.remaining, fiveH: agg["5h"].remaining }, color)}</div>
    <div class="agg-copy">
      <div class="agg-title">池均已用</div>
      ${row("月度", "monthly")}
      ${row("周度", "weekly")}
      ${row("5小时", "5h")}
      <div class="agg-note">${agg.accounts} 个启用 API 的算术平均</div>
    </div>
  </div>`;
}

function quotaSummaryText(a) {
  if (a.billing_mode === "balance" && a.source === "free") return "按量计费";
  const parts = [];
  for (const [kind, label] of [["monthly", t("月")], ["weekly", t("周")], ["5h", "5h"]]) {
    const w = findWindow(a, kind);
    if (!w || w.display === "balance") continue;
    const rem = remainingPct(w);
    if (rem != null) parts.push(`${label} ${Math.round(rem)}%`);
  }
  if (!parts.length) {
    const bal = (a.windows || []).find((w) => w.display === "balance");
    if (bal) {
      const sym = bal.symbol || "";
      const amount = bal.balance ?? bal.limit;
      return `余额 ${sym ? fmtMoney(amount, sym) : fmtUnits(amount)}`;
    }
  }
  return parts.join(" · ");
}

// ---------------- official subscription quota (ChatGPT / Claude Code) ----------------

function officialColor(_tool) {
  // 官方订阅统一使用单一官方色（不同官方柱子/官方卡片不再按厂商染色），
  // 与 Tierbend 图柱体、对比条、图例保持同一琥珀色，避免跨区跳变。
  return OFFICIAL.bar;
}

function officialUnavailableText(item) {
  if (item.credential_status === "not_found") return "未检测到官方登录";
  if (item.credential_status === "parse_error") return "凭据文件异常";
  if (item.credential_status === "expired") return "登录已过期";
  if (!item.success && item.error) return "查询失败 · 点击重试";
  return "暂无额度数据";
}

function officialSummaryText(item) {
  const parts = [];
  for (const [kind, label] of [["monthly", t("月")], ["weekly", t("周")], ["5h", "5h"]]) {
    const w = findWindow(item, kind);
    if (!w || w.display === "balance") continue;
    const rem = remainingPct(w);
    if (rem != null) parts.push(`${label} ${Math.round(rem)}%`);
  }
  if (item.credits_balance != null) parts.push(`Credits $${fmtUnits(item.credits_balance)}`);
  const extra = item.extra_usage;
  if (extra?.is_enabled && extra.used_credits != null) {
    const sym = extra.currency === "USD" ? "$" : extra.currency === "CNY" ? "¥" : (extra.currency || "");
    parts.push(`超额 ${sym}${fmtUnits(extra.used_credits)}`);
  }
  return parts.join(" · ");
}

function tierbendRangeInfo(windows, range) {
  const current = windows?.[range] || {};
  const points = Array.isArray(current.points) ? current.points : [];
  const bucket = Number(current.bucket_seconds) || (range === "5h" || range === "day" ? 3600 : 86400);
  const fallbackRange = { "5h": 5 * 3600, day: 86400, week: 7 * 86400, month: 30 * 86400 }[range] || 30 * 86400;
  const rangeSeconds = points.length ? points.length * bucket : fallbackRange;
  return { current, points, bucket, rangeSeconds };
}

function tierbendPointTotals(point, app) {
  if (!app) {
    return {
      native: Number(point?.native_tokens) || 0,
      pool: Number(point?.pool_tokens) || 0,
    };
  }
  const a = point?.agents?.[app] || {};
  return {
    native: Number(a.native_tokens) || 0,
    pool: Number(a.pool_tokens) || 0,
  };
}

function tierbendFrameSvg(labelText = "") {
  const W = 720, H = 176, L = 46, R = 16, T = 20, B = 34;
  const plotW = W - L - R, plotH = H - T - B, baseY = T + plotH;
  const lines = [T, T + plotH / 2, baseY]
    .map((y) => `<line class="pool-grid" x1="${L}" y1="${y.toFixed(1)}" x2="${W - R}" y2="${y.toFixed(1)}"/>`)
    .join("");
  const tracks = Array.from({ length: 30 }, (_, i) => {
    const slot = plotW / 30;
    const barW = Math.min(8, Math.max(3, slot * 0.42));
    const cx = L + slot * (i + 0.5);
    const x = cx - barW / 2;
    return `<rect class="pool-slot-track" x="${(x - 0.5).toFixed(2)}" y="${T}" width="${(barW + 1).toFixed(2)}" height="${plotH}" rx="${((barW + 1) / 2).toFixed(2)}"/>`;
  }).join("");
  const empty = labelText
    ? `<text class="pool-empty-label" x="${((L + W - R) / 2).toFixed(1)}" y="${((T + baseY) / 2 + 4).toFixed(1)}" text-anchor="middle">${esc(labelText)}</text>`
    : "";
  return `<div class="pool-chart-wrap"><svg class="pool-chart tierbend-chart" viewBox="0 0 ${W} ${H}" role="img" aria-label="Tierbend 模式按时间的官方用量与聚合用量">${lines}${tracks}${empty}</svg></div>`;
}

function tierbendChartSvg(windows, range, app) {
  const { points, rangeSeconds } = tierbendRangeInfo(windows, range);
  const series = points.map((p, i) => {
    const t = tierbendPointTotals(p, app);
    return {
      i,
      ts: Number(p.ts) || 0,
      native: Math.max(0, t.native),
      pool: Math.max(0, t.pool),
    };
  });
  if (!series.length) return tierbendFrameSvg("当前时间范围内暂无请求样本");
  const firstData = series.findIndex((p) => p.native > 0 || p.pool > 0);
  const hasData = firstData >= 0;
  // 与资源池用量图一致：槽位宽度按标准窗口固定，数据自最早有数据的桶靠左排布，右侧留空。
  const visible = hasData ? series.slice(firstData) : [];
  const W = 720, H = 176, L = 46, R = 16, T = 20, B = 34;
  const plotW = W - L - R, plotH = H - T - B, baseY = T + plotH;
  const slot = plotW / Math.max(1, series.length);
  const barW = Math.min(8, Math.max(3, slot * 0.42));
  const maxTotal = Math.max(1, ...series.map((p) => p.native + p.pool));
  const yMax = maxTotal * 1.12;
  const y = (v) => baseY - (Math.max(0, Math.min(yMax, v)) / yMax) * plotH;
  const grid = [0, yMax / 2, yMax].map((v) => {
    const yy = y(v);
    return `<line class="pool-grid" x1="${L}" y1="${yy.toFixed(1)}" x2="${W - R}" y2="${yy.toFixed(1)}"/><text class="pool-axis" x="${L - 6}" y="${(yy + 3.5).toFixed(1)}" text-anchor="end">${esc(fmtTokens(Math.round(v)))}</text>`;
  }).join("");
  let defs = `<linearGradient id="tierbend-pool-fill" x1="0" y1="1" x2="0" y2="0"><stop offset="0%" stop-color="${POOL_GRADIENT[0]}"/><stop offset="100%" stop-color="${POOL_GRADIENT[1]}"/></linearGradient>`, bars = "", labels = "", tracks = "";
  const rangeKey = String(range || "month").replace(/[^a-zA-Z0-9_-]/g, "_");
  visible.forEach((p, i) => {
    const cx = L + slot * (i + 0.5);
    const x = cx - barW / 2;
    tracks += `<rect class="pool-slot-track" x="${(x - 0.5).toFixed(2)}" y="${T}" width="${(barW + 1).toFixed(2)}" height="${plotH}" rx="${((barW + 1) / 2).toFixed(2)}"/>`;
  });
  const labelIdxs = xLabelIndices(visible.length, slot);
  visible.forEach((p, i) => {
    const cx = L + slot * (i + 0.5);
    const x = cx - barW / 2;
    const total = p.native + p.pool;
    if (total > 0) {
      const poolH = (p.pool / yMax) * plotH;
      const nativeH = (p.native / yMax) * plotH;
      const yTop = baseY - poolH - nativeH;
      const clipId = `tierbend-clip-${rangeKey}-${p.i}`;
      defs += `<clipPath id="${clipId}"><path d="${roundedTopBarPath(x, yTop, barW, baseY, barW / 2)}"/></clipPath>`;
      const poolRect = p.pool > 0
        ? `<rect x="${x.toFixed(2)}" y="${(baseY - poolH).toFixed(2)}" width="${barW.toFixed(2)}" height="${(poolH + 0.4).toFixed(2)}" fill="url(#tierbend-pool-fill)"/>`
        : "";
      const nativeRect = p.native > 0
        ? `<rect x="${x.toFixed(2)}" y="${(baseY - poolH - nativeH).toFixed(2)}" width="${barW.toFixed(2)}" height="${(nativeH + 0.4).toFixed(2)}" fill="${OFFICIAL.bar}"/>`
        : "";
      const label = fmtBucketLabel(p.ts, rangeSeconds);
      bars += `<g class="tierbend-bar"><title>${esc(`${label} · 官方 ${fmtTokens(p.native)} Tokens · 聚合 ${fmtTokens(p.pool)} Tokens · 合计 ${fmtTokens(total)} Tokens`)}</title><g clip-path="url(#${clipId})">${poolRect}${nativeRect}</g></g>`;
    }
    if (labelIdxs.has(i)) {
      labels += `<text class="pool-x-label tierbend-x-label" x="${cx.toFixed(1)}" y="${H - 10}" text-anchor="middle">${esc(fmtBucketLabel(p.ts, rangeSeconds))}</text>`;
    }
  });
  const emptyLabel = hasData
    ? ""
    : `<text class="pool-empty-label" x="${(L + plotW / 2).toFixed(1)}" y="${(T + plotH / 2 + 4).toFixed(1)}" text-anchor="middle">当前时间范围内暂无请求样本</text>`;
  return `<div class="pool-chart-wrap"><svg class="pool-chart tierbend-chart" viewBox="0 0 ${W} ${H}" role="img" aria-label="Tierbend 模式按时间统计的官方用量与聚合用量柱状图"><defs>${defs}</defs>${grid}${tracks}${bars}${emptyLabel}${labels}</svg></div>`;
}

function tierbendChartHtml() {
  const oq = state.officialQuota;
  const range = TIERBEND_RANGES.some((r) => r.id === state.tierbendRange) ? state.tierbendRange : "month";
  const windows = oq?.tierbend_usage || {};
  const selected = state.filters?.app || "";
  const controls = `<div class="seg-group" role="group" aria-label="Tierbend 模式时间范围">
      ${TIERBEND_RANGES.map((r) => `<button class="seg-btn ${range === r.id ? "active" : ""}" type="button" data-tierbend-range="${r.id}">${r.label}</button>`).join("")}
    </div>`;
  const head = (saved = "") => `<div class="tierbend-chart-head">
      <div class="tierbend-head-left">
        <div class="tierbend-legend">
          <span><i class="compare-dot native"></i>官方用量</span>
          <span><i class="compare-dot pool"></i>聚合用量</span>
          ${saved}
        </div>
      </div>
      ${controls}
    </div>`;
  if (!oq) {
    return `<div class="tierbend-chart-block">${head()}${tierbendFrameSvg()}</div>`;
  }
  if (oq.error) {
    return `<div class="tierbend-chart-block">${head()}<div class="official-empty warn">Tierbend 模式用量读取失败：${esc(oq.error)}</div></div>`;
  }
  const { points } = tierbendRangeInfo(windows, range);
  let nativeTotal = 0;
  let poolTotal = 0;
  for (const p of points) {
    const t = tierbendPointTotals(p, selected);
    nativeTotal += Math.max(0, t.native);
    poolTotal += Math.max(0, t.pool);
  }
  const total = nativeTotal + poolTotal;
  const tailNote = selected ? `（筛选：${esc(selected)}）` : "";
  const saved = total > 0 && poolTotal > 0
    ? `<span class="tierbend-saved">聚合占 ${Math.round((poolTotal / total) * 100)}% · 约省 ${fmtTokens(poolTotal)} 官方 Token${tailNote}</span>`
    : "";
  return `<div class="tierbend-chart-block">${head(saved)}${total > 0 ? tierbendChartSvg(windows, range, selected) : `<div class="official-empty">暂无请求记录，成功调用后显示用量对比。</div>`}</div>`;
}

function renderOfficialCard(item) {
  const color = officialColor(item.tool);
  const rem = {
    monthly: remainingPct(findWindow(item, "monthly")),
    weekly: remainingPct(findWindow(item, "weekly")),
    fiveH: remainingPct(findWindow(item, "5h")),
  };
  const summary = item.success ? officialSummaryText(item) : officialUnavailableText(item);
  const plan = item.plan_name ? `<span class="official-plan">${esc(item.plan_name)}</span>` : "";
  const statusClass = item.success ? "official" : (item.credential_status === "not_found" ? "neutral" : "warn");
  return `<article class="quota-card compact official-card ${item.success ? "" : "unavailable"}" style="--official-color:${color}" data-action="quota-refresh" data-official="${esc(item.tool)}" tabindex="0" aria-label="${esc(item.label)} 官方额度，悬停查看详情，点击重新查询">
    <div class="quota-gauge-wrap">${gaugeSvg(rem, color)}</div>
    <div class="quota-card-body">
      <div class="official-card-head">
        <span class="official-logo">${appLogoHtml(item.tool === "codex" ? "Codex" : "Claude Code")}</span>
        <span class="qcard-name">${esc(item.label)}</span>
        ${plan}
        <span class="official-pill">官方</span>
      </div>
      <div class="quota-card-meta">
        <span class="qcard-badge ${statusClass}">${item.success ? "官方订阅" : "未连接"}</span>
        <span class="quota-summary">${esc(summary)}</span>
      </div>
    </div>
  </article>`;
}

function skeletonCardHtml(cls = "") {
  return `<div class="quota-card compact ${cls} quota-skeleton" aria-hidden="true"><span class="skeleton-circle"></span><span class="skeleton-lines"><span></span><span></span></span></div>`;
}

function poolAggregateSkeletonHtml() {
  return `<div class="quota-aggregate quota-skeleton" aria-hidden="true">
    <div class="quota-gauge-big">${gaugePlaceholderSvg()}</div>
    <div class="agg-copy">
      <span class="skeleton-line w45"></span>
      <span class="skeleton-line w75"></span>
      <span class="skeleton-line w70"></span>
      <span class="skeleton-line w65"></span>
      <span class="skeleton-line w55"></span>
    </div>
  </div>`;
}

function renderOfficialSection() {
  const oq = state.officialQuota;
  const head = `<div class="official-head">
      <div class="official-head-copy"><span class="official-title">Tierbend 模式用量统计</span><span class="official-sub">主 Agent 官方模型 · 子 Agent 聚合模型（按 Agent 对比；下方为官方订阅套餐额度）</span></div>
      <span class="official-badge">主官方 · 子聚合</span>
    </div>`;
  if (!oq) {
    return `<div class="official-section">${head}${tierbendChartHtml()}<div class="official-grid">${skeletonCardHtml("official-card")}${skeletonCardHtml("official-card")}</div></div>`;
  }
  if (oq.error) {
    return `<div class="official-section">${head}<div class="official-empty warn">Tierbend 模式用量读取失败：${esc(oq.error)}</div></div>`;
  }
  const items = oq.items || [];
  return `<div class="official-section">${head}${tierbendChartHtml()}<div class="official-grid">${items.map(renderOfficialCard).join("") || `<div class="official-empty">未检测到官方登录</div>`}</div></div>`;
}

function fmtIsoShort(value) {
  const d = new Date(String(value || ""));
  if (Number.isNaN(d.getTime())) return String(value || "");
  const p = (x) => String(x).padStart(2, "0");
  return `${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}`;
}

function officialWindowTipTitle(w) {
  const name = String(w?.name || w?.key || "");
  const map = {
    five_hour: "5 小时",
    seven_day: "每周",
    seven_day_opus: "本周 · Opus",
    seven_day_sonnet: "本周 · Sonnet",
    seven_day_fable: "本周 · Fable",
    "30_day": "30 天",
  };
  return map[name] || w?.label || name || "周期";
}

function officialTipHtml(item) {
  const lines = [];
  if (item.plan_name) lines.push(`<div class="qt-line qt-strong">套餐：${esc(item.plan_name)}</div>`);
  if (item.error) lines.push(`<div class="qt-error">${esc(item.error)}</div>`);
  else if (!item.success && item.credential_message) {
    lines.push(`<div class="qt-error">${esc(item.credential_message)}</div>`);
  }
  const ws = item.windows || [];
  if (ws.length) {
    const seen = new Set();
    for (const w of ws) {
      const name = String(w.name || w.key || "");
      if (seen.has(name)) continue;
      seen.add(name);
      lines.push(quotaWindowTipLine(w, officialWindowTipTitle(w), name === "five_hour" || name === "seven_day" || name === "30_day"));
    }
  } else if (!item.error && item.credential_status !== "not_found") {
    lines.push(`<div class="qt-line qt-muted">暂无额度窗口数据</div>`);
  }
  const extra = item.extra_usage;
  if (extra && (extra.is_enabled || extra.used_credits != null || extra.monthly_limit != null)) {
    const sym = extra.currency === "USD" ? "$" : extra.currency === "CNY" ? "¥" : (extra.currency || "");
    const used = extra.used_credits != null ? `${sym}${fmtUnits(extra.used_credits)}` : "—";
    const limit = extra.monthly_limit != null ? `${sym}${fmtUnits(extra.monthly_limit)}` : "—";
    const util = extra.utilization != null ? `（${Math.round(extra.utilization)}%）` : "";
    lines.push(`<div class="qt-line">超额用量：已用 ${esc(used)} / ${esc(limit)}${esc(util)}</div>`);
  }
  if (item.credits_balance != null) {
    lines.push(`<div class="qt-line">Credits 余额：${fmtMoney(item.credits_balance, "$")}</div>`);
  }
  const rc = item.reset_credits?.expires_at || [];
  if (rc.length) {
    const nearest = rc.find((x) => x);
    lines.push(`<div class="qt-line">可用重置次数：<strong>${rc.length}</strong>${nearest ? ` <span class="qt-sub">最近到期 ${esc(fmtIsoShort(nearest))}</span>` : ""}</div>`);
  }
  const c = item.comparison || {};
  if ((Number(c.native_tokens) || 0) + (Number(c.pool_tokens) || 0) > 0) {
    lines.push(`<div class="qt-line">近 ${esc(c.days || 7)} 天 Tierbend 模式：官方原生（主 Agent）${fmtTokens(c.native_tokens || 0)} Tokens · 聚合接口（子 Agent）${fmtTokens(c.pool_tokens || 0)} Tokens · 约节省 ${fmtTokens(c.saved_tokens || 0)} 官方 Token</div>`);
  }
  lines.push(`<div class="qt-meta">${esc(fmtUpdatedAgo(item.queried_at || state.officialQuota?.generated_at))} · 点击重新查询</div>`);
  return lines.join("");
}

function renderQuotaCard(a) {
  const color = colorFor(a.name);
  const sourceLabel = { live: "实时", configured: "周期预算", free: "免费", error: "查询失败" }[a.source] || a.source;
  const badgeCls = a.source === "live" ? "live" : a.source === "free" ? "free" : "";
  const summary = quotaSummaryText(a);
  const windows = a.windows || [];
  const free = !windows.length && !a.error;
  return `<article class="quota-card compact" data-action="quota-refresh" data-account="${esc(a.name)}" tabindex="0" aria-label="${esc(a.name)} 余量，悬停查看详情，点击重新查询">
    <div class="quota-gauge-wrap">${quotaGaugeSvg(a)}</div>
    <div class="quota-card-body">
      <div class="qcard-head">
        <span class="qcard-dot" style="background:${color}"></span>
        <span class="qcard-name">${esc(a.name)}</span>
        <span class="qcard-provider">${esc(a.provider)}</span>
      </div>
      <div class="quota-card-meta">
        <span class="qcard-badge ${badgeCls}">${esc(sourceLabel)}</span>
        <span class="quota-summary">${esc(a.error ? "查询失败 · 点击重试" : (summary || (free ? "未计量" : "—")))}</span>
      </div>
    </div>
  </article>`;
}

function quotaWindowTipLine(w, title, strong = false) {
  if (!w) return `<div class="qt-line qt-muted">${title}：无数据</div>`;
  const used = Math.min(100, Math.max(0, Number(w.percent) || 0));
  const rem = 100 - used;
  const extras = [];
  if (w.reset_in_seconds != null) {
    const resetAt = w.reset_at != null ? Number(w.reset_at) : (Date.now() / 1000 + Number(w.reset_in_seconds));
    extras.push(`${fmtResetDate(resetAt)} 重置（${fmtReset(w.reset_in_seconds)}后）`);
  }
  const timePct = timeProgressPct(w);
  if (timePct != null) extras.push(`时间进度 ${Math.round(timePct)}%（${paceText(used, timePct)}）`);
  let amount = "";
  if (w.used != null && w.limit != null) {
    const sym = w.symbol || "";
    const usedTxt = sym ? fmtMoney(w.used, sym) : `${fmtUnits(w.used)}${w.unit && w.unit !== "额度点" ? ` ${w.unit}` : ""}`;
    const limitTxt = sym ? fmtMoney(w.limit, sym) : `${fmtUnits(w.limit)}${w.unit && w.unit !== "额度点" ? ` ${w.unit}` : ""}`;
    amount = ` · 已用 ${usedTxt} / ${limitTxt}`;
  }
  return `<div class="qt-line ${strong ? "qt-strong" : ""}">${title}剩余 ${Math.round(rem)}%${amount}${extras.length ? `<div class="qt-sub">${esc(extras.join(" · "))}</div>` : ""}</div>`;
}

function quotaTipHtml(a) {
  const w5 = findWindow(a, "5h");
  const ww = findWindow(a, "weekly");
  const wm = findWindow(a, "monthly");
  const lines = [];
  if (a.error) lines.push(`<div class="qt-error">${esc(a.error)}</div>`);
  if (w5 || ww || wm) {
    lines.push(quotaWindowTipLine(wm, "每月", true));
    lines.push(quotaWindowTipLine(ww, "每周"));
    lines.push(quotaWindowTipLine(w5, "5 小时"));
  } else if (!a.error) {
    const bal = (a.windows || []).find((w) => w.display === "balance");
    if (bal) {
      const sym = bal.symbol || "";
      lines.push(`<div class="qt-line">${esc(bal.label || "账户余额")}：${esc(sym)}${fmtUnits(bal.balance ?? bal.limit)}</div>`);
    } else if (a.billing_mode === "balance") {
      lines.push(`<div class="qt-line">按量计费 · 无公开余额接口，仅统计本地请求用量</div>`);
    } else {
      lines.push(`<div class="qt-line">免费 / 未计量</div>`);
    }
  }
  lines.push(`<div class="qt-meta">${esc(fmtUpdatedAgo(a.updated_at || state.quota?.generated_at))} · 点击重新查询</div>`);
  return lines.join("");
}

function placeQuotaTip(tip, x, y) {
  const tw = tip.offsetWidth || 320;
  const th = tip.offsetHeight || 140;
  let px = x;
  let py = y;
  if (px + tw > window.innerWidth - 8) px = Math.max(8, x - tw - 24);
  if (py + th > window.innerHeight - 8) py = Math.max(8, window.innerHeight - th - 8);
  tip.style.left = `${px}px`;
  tip.style.top = `${py}px`;
}

function showQuotaTip(event) {
  const tip = $("#quota-tip");
  if (!tip) return;
  const card = event.target.closest?.(".quota-card");
  if (!card) { tip.hidden = true; return; }
  const official = card.dataset.official || "";
  if (official) {
    const item = (state.officialQuota?.items || []).find((i) => i.tool === official);
    if (!item) { tip.hidden = true; return; }
    const key = `official:${official}`;
    if (tip.dataset.account !== key) {
      tip.dataset.account = key;
      tip.innerHTML = officialTipHtml(item);
    }
    tip.hidden = false;
    placeQuotaTip(tip, event.clientX + 14, event.clientY + 16);
    return;
  }
  const name = card.dataset.account;
  const acc = (state.quota?.accounts || []).find((a) => a.name === name);
  if (!acc) { tip.hidden = true; return; }
  const key = `account:${name}`;
  if (tip.dataset.account !== key) {
    tip.dataset.account = key;
    tip.innerHTML = quotaTipHtml(acc);
  }
  tip.hidden = false;
  placeQuotaTip(tip, event.clientX + 14, event.clientY + 16);
}

const QUOTA_HELP_HTML = `<span class="help-wrap"><span class="help-dot" tabindex="0" role="note" aria-label="资源池只统计包月套餐；按 token 计费的 API 会在套餐用尽后参与调度">?</span><span class="help-tip" role="tooltip">资源池只统计包月套餐<br>按 token 计费的 API 会在套餐用尽后参与调度</span></span>`;

function quotaTitleHtml() {
  return `<h2>用量</h2>${QUOTA_HELP_HTML}`;
}

function renderQuota() {
  const q = state.quota;
  const official = renderOfficialSection();
  if (!q) {
    return `<section class="panel quota-panel">
      <div class="section-head">
        <div class="section-title">${quotaTitleHtml()}</div>
      </div>
      ${official}
      ${poolProgressHtml()}
      <div class="quota-usage-head"><span class="norm-title">资源池使用额度</span></div>
      <div class="quota-usage-layout">
        ${poolAggregateSkeletonHtml()}
        <div class="quota-scroll-list" tabindex="0" aria-label="单个供应商额度">${Array.from({ length: 4 }, () => skeletonCardHtml()).join("")}</div>
      </div>
    </section>`;
  }
  const accounts = (q.accounts || []).filter((a) => a.state !== "disabled");
  return `<section class="panel quota-panel">
    <div class="section-head">
      <div class="section-title">${quotaTitleHtml()}</div>
    </div>
    ${official}
    ${poolProgressHtml()}
    <div class="quota-usage-head"><span class="norm-title">资源池使用额度</span></div>
    <div class="quota-usage-layout">
      ${poolAggregateHtml()}
      <div class="quota-scroll-list" tabindex="0" aria-label="单个供应商额度">${accounts.map(renderQuotaCard).join("") || `<div class="empty">暂无启用账号</div>`}</div>
    </div>
  </section>`;
}

// ---------------- usage dashboard ----------------

function selectedSummary() {
  if (!state.selectedAccount) return state.usage.summary || {};
  const base = state.usage.summary || {};
  const acc = state.selectedAccount;
  const sum = {
    requests: 0, ok: 0, errors: 0, input_tokens: 0, output_tokens: 0, tokens: 0,
    cache_read_tokens: 0, cache_create_tokens: 0, reasoning_tokens: 0, weighted_units: 0,
    new_input_tokens: 0, cost: 0,
  };
  for (const b of state.usage.buckets || []) {
    const m = b.accounts?.[acc];
    if (!m) continue;
    for (const k of Object.keys(sum)) sum[k] += Number(m[k]) || 0;
  }
  sum.errors = Math.max(0, sum.requests - sum.ok);
  sum.cache_hit_rate = sum.input_tokens > 0 ? sum.cache_read_tokens / sum.input_tokens : 0;
  return sum;
}

function chartSvg() {
  const u = state.usage;
  const metric = state.metric;
  const meta = METRICS[metric];
  const metricLabel = meta ? t(meta.label) : metric;
  const accounts = accountOrder();
  const buckets = u.buckets || [];
  const sel = state.selectedAccount;
  const values = buckets.map((b) => {
    if (sel) return Number(b.accounts?.[sel]?.[metric]) || 0;
    return Number(b.total?.[metric]) || 0;
  });
  const max = Math.max(0, ...values);
  if (max <= 0) return `<div class="chart-empty">暂无用量</div>`;
  const W = 960, H = 250, L = 58, R = 12, T = 14, B = 28;
  const plotW = W - L - R, plotH = H - T - B;
  const step = plotW / Math.max(1, buckets.length);
  const barW = Math.min(26, Math.max(4, step * 0.56));
  const grid = [0, 0.5, 1].map((f) => {
    const y = T + plotH - f * plotH;
    return `<line class="chart-grid" x1="${L}" y1="${y.toFixed(1)}" x2="${W - R}" y2="${y.toFixed(1)}"/><text class="chart-axis-label" x="${L - 8}" y="${(y + 3.5).toFixed(1)}" text-anchor="end">${esc(meta.fmt(max * f))}</text>`;
  }).join("");
  let bars = "";
  let labels = "";
  const labelStep = Math.max(1, Math.ceil(buckets.length / 8));
  buckets.forEach((b, i) => {
    const x = L + i * step + (step - barW) / 2;
    let yBottom = T + plotH;
    const names = sel ? [sel] : accounts;
    for (const name of names) {
      const m = sel ? b.accounts?.[sel] : b.accounts?.[name];
      const v = Number(m?.[metric]) || 0;
      if (v <= 0) continue;
      const h = Math.max(1, (v / max) * plotH);
      const y = Math.min(yBottom, T + plotH - h);
      const drawH = yBottom - y;
      if (drawH > 0) {
        bars += `<rect class="chart-seg" x="${x.toFixed(2)}" y="${y.toFixed(2)}" width="${barW.toFixed(2)}" height="${drawH.toFixed(2)}" rx="2.5" fill="${colorFor(name)}" data-chart-account="${esc(name)}" data-chart-bucket="${i}" data-chart-value="${v}" data-chart-metric="${metric}"></rect>`;
      }
      yBottom = y;
    }
    if (i % labelStep === 0) {
      labels += `<text class="chart-axis-label" x="${(x + barW / 2).toFixed(1)}" y="${H - 8}" text-anchor="middle">${esc(b.label)}</text>`;
    }
  });
  return `<svg class="chart-svg" viewBox="0 0 ${W} ${H}" role="img" aria-label="用量趋势">
    <rect class="chart-blank" x="0" y="0" width="${W}" height="${H}" fill="transparent"/>
    ${grid}${bars}${labels}
  </svg>`;
}

function kpiGridHtml(s, sel = state.selectedAccount) {
  const unit = state.overview?.pricing_unit || state.usage?.pricing_unit || "额度点";
  const unitLabel = unit === "额度点" ? t("额度点") : unit;
  const success = s.requests > 0 ? s.ok / s.requests : 0;
  const open = `<button class="kpi" type="button" data-action="refresh" title="点击刷新">`;
  return `<div class="kpi-strip">
    ${open}
      <span class="kpi-label">总成本 <span class="est-tag" title="按本地 pricing 配置静态单价估算，非上游账单">估算</span></span>
      <strong class="kpi-value">${fmtCost(s.cost || 0, true)}</strong>
      <span class="kpi-sub">${fmtUnits(s.weighted_units || 0)} ${esc(unitLabel)}${sel ? " · " + esc(sel) : ""}</span>
    </button>
    ${open}
      <span class="kpi-label">总请求数</span>
      <strong class="kpi-value">${fmtNum(s.requests)}</strong>
      <span class="kpi-sub">成功率 ${pct(success)}</span>
    </button>
    ${open}
      <span class="kpi-label">真实消耗 Tokens</span>
      <strong class="kpi-value">${fmtTokens((s.input_tokens || 0) + (s.output_tokens || 0))}</strong>
      <span class="kpi-sub">输入 ${fmtTokens(s.input_tokens || 0)} · 输出 ${fmtTokens(s.output_tokens || 0)}</span>
    </button>
    ${open}
      <span class="kpi-label">缓存命中率</span>
      <strong class="kpi-value">${pct(s.cache_hit_rate || 0)}</strong>
      <span class="kpi-sub">创建 ${fmtTokens(s.cache_create_tokens || 0)} · 命中 ${fmtTokens(s.cache_read_tokens || 0)}</span>
    </button>
  </div>`;
}

function renderFilterRow() {
  const f = state.usage?.filters || {};
  const filters = state.filters;
  const providers = f.providers || [];
  const models = f.models || [];
  const apps = f.apps || [];
  const providerOpts = providers.map((v) => `<option value="${esc(v)}" ${v === filters.provider ? "selected" : ""}>${esc(v)}</option>`).join("");
  const modelOpts = models.map((v) => `<option value="${esc(v)}" ${v === filters.model ? "selected" : ""}>${esc(v)}</option>`).join("");
  const appChips = [
    `<button class="app-chip ${!filters.app ? "active" : ""}" type="button" data-filter-app="">全部</button>`,
    ...apps.map((a) => `<button class="app-chip ${filters.app === a ? "active" : ""}" type="button" data-filter-app="${esc(a)}">${appLogoHtml(a)}<span>${esc(a)}</span></button>`),
  ].join("");
  return `<div class="filter-row">
    <select class="filter-select" id="stats-range" aria-label="时间范围">
      ${Object.entries(RANGE_LABELS).map(([k, label]) => `<option value="${k}" ${state.usageRange === k ? "selected" : ""}>${label}</option>`).join("")}
    </select>
    <div class="app-chips" role="group" aria-label="应用">${appChips}</div>
    <select class="filter-select" id="stats-provider" aria-label="供应商">
      <option value="">全部供应商</option>${providerOpts}
    </select>
    <select class="filter-select" id="stats-model" aria-label="模型">
      <option value="">全部模型</option>${modelOpts}
    </select>
    <select class="filter-select" id="stats-status" aria-label="状态">
      <option value="">全部状态</option>
      <option value="true" ${filters.ok === "true" ? "selected" : ""}>成功</option>
      <option value="false" ${filters.ok === "false" ? "selected" : ""}>失败</option>
    </select>
    <span class="filter-spacer"></span>
  </div>`;
}

function renderUsagePanel() {
  const u = state.usage;
  const s = selectedSummary();
  const sel = state.selectedAccount;
  const accountsWithData = accountOrder().filter((n) =>
    (u.buckets || []).some((b) => Number(b.accounts?.[n]?.[state.metric]) > 0)
  );
  const legend = [
    `<button class="legend-btn ${sel ? "" : "active"}" type="button" data-legend-account="">全部</button>`,
    ...accountsWithData.map((n) => `<button class="legend-btn ${sel === n ? "active" : ""}" type="button" data-legend-account="${esc(n)}">${dot(n)}${esc(n)}</button>`),
  ].join("");
  return `<section class="panel usage-panel">
    <div class="usage-head">
      <h2>用量</h2>
      <div class="tabs" role="tablist" aria-label="指标">
        ${Object.entries(METRICS).map(([k, m]) => `<button class="tab ${state.metric === k ? "active" : ""}" type="button" data-usage-metric="${k}">${esc(t(m.label))}</button>`).join("")}
      </div>
    </div>
    ${kpiGridHtml(s)}
    <div class="chart-block">
      <div class="chart-head">
        <h3>${esc(t(METRICS[state.metric].label))} · ${esc(rangeLabel(state.usageRange))}</h3>
        <div class="chart-legend">${legend}</div>
      </div>
      <div class="chart-wrap">${chartSvg()}</div>
    </div>
  </section>`;
}

function breakdownNameHtml(kind, key) {
  if (kind === "providers") {
    return `<span class="row-key"><span class="key-dot" style="background:${colorForProvider(key)}"></span><span class="cell-main">${esc(key || "—")}</span></span>`;
  }
  if (kind === "apps") return appTag(key || "—");
  return `<span class="cell-main">${esc(key || "—")}</span>`;
}

function renderBreakdownTable(rows, kind) {
  if (!rows.length) return `<div class="empty-state"><strong>暂无数据</strong><span>当前筛选范围内没有记录</span></div>`;
  const body = rows.map((r) => `<tr>
    <td>${breakdownNameHtml(kind, r.key)}</td>
    <td class="num">${fmtNum(r.requests)}</td>
    <td class="num">${fmtCost(r.cost || 0)}</td>
    <td class="num">${fmtTokens(r.tokens || 0)}</td>
    <td class="num">${pct(r.cache_hit_rate || 0)}</td>
    <td class="num">${pct(r.success_rate || 0)}</td>
    <td class="num">${r.speed_tps != null ? `${fmtNum(r.speed_tps)} tok/s` : "—"}</td>
    <td class="num">${r.avg_ttft_ms != null ? fmtDuration(r.avg_ttft_ms) : "—"}</td>
  </tr>`).join("");
  return `<div class="table-wrap"><table class="data-table">
    <thead><tr>
      <th scope="col">${kind === "providers" ? "供应商" : kind === "models" ? "模型" : "应用"}</th>
      <th scope="col" class="num">请求数</th><th scope="col" class="num" title="本地单价估算">成本 <span class="est-tag">估算</span></th><th scope="col" class="num">Tokens</th>
      <th scope="col" class="num">命中率</th><th scope="col" class="num">成功率</th>
      <th scope="col" class="num">速度</th><th scope="col" class="num">首字</th>
    </tr></thead>
    <tbody>${body}</tbody>
  </table></div>`;
}

function renderLogTable() {
  const rows = state.requests?.requests || [];
  if (!rows.length) {
    return `<div class="empty-state"><strong>暂无请求记录</strong><span>在「Agent」打开客户端开关，或通过 /v1 发送请求后，这里会显示明细、尝试链与费用（本地估算）</span><div class="empty-actions"><button class="btn small primary" type="button" data-action="goto" data-view="agents">去 Agent</button><button class="btn small" type="button" data-action="goto" data-view="providers">配置供应商</button></div></div>`;
  }
  const body = rows.map((r) => {
    const ok = r.status < 400;
    const estimated = Boolean(r.usage_estimated);
    const out = Number(r.output_tokens) || 0;
    let genMs = Number(r.duration_ms) || 0;
    if (r.first_token_ms != null && genMs > r.first_token_ms) genMs -= r.first_token_ms;
    const speed = !estimated && out > 0 && genMs > 0 ? out / (genMs / 1000) : null;
    const newInput = r.new_input_tokens ?? Math.max(0, (Number(r.input_tokens) || 0) - (Number(r.cache_read_tokens) || 0) - (Number(r.cache_create_tokens) || 0));
    const attempts = Array.isArray(r.attempts) ? r.attempts : [];
    const attemptHtml = attempts.length ? `<details class="attempt-details"><summary>尝试链 ${attempts.length}</summary><div class="attempt-list">${attempts.map((a, i) => `<div class="attempt-row"><span class="attempt-idx">#${i + 1}</span><span>${esc(a.account || "-")}${a.provider ? ` · ${esc(a.provider)}` : ""}</span><span class="attempt-st">${esc(a.status ?? "")}</span><span class="attempt-err">${esc((a.error || "").slice(0, 140))}</span><span class="attempt-ms">${a.duration_ms != null ? `${esc(a.duration_ms)}ms` : ""}</span></div>`).join("")}</div></details>` : "";
    return `<tr>
      <th scope="row">${fmtTime(r.ts)}</th>
      <td>${appTag(r.app || protocolLabel(r.client_protocol))}</td>
      <td><div class="cell-main">${esc(r.provider || "-")}</div><div class="cell-sub">${esc(r.account || "-")}</div></td>
      <td><div class="cell-main">${esc(r.route)}</div><div class="cell-sub">${esc(r.upstream_model || "-")}</div></td>
      <td class="num">${fmtCost(r.cost || 0)}</td>
      <td class="num">${estimated ? "—" : fmtNum(newInput)}</td>
      <td class="num">${estimated ? "—" : fmtNum(out)}</td>
      <td class="num" title="${estimated ? "上游未返回 usage" : `缓存写 ${fmtNum(r.cache_create_tokens || 0)}`}">${estimated ? "—" : fmtNum(r.cache_read_tokens || 0)}</td>
      <td class="num">${speed == null ? "—" : `${fmtNum(speed)} tok/s`}</td>
      <td class="num">${r.first_token_ms != null ? fmtDuration(r.first_token_ms) : "—"}</td>
      <td><span class="${ok ? "ok" : "bad"}">${esc(r.status)}</span>${estimated ? ` <span class="pill warn" title="上游未返回 usage，本行用量/缓存/速度为估算值，不参与额度与缓存命中统计">估算</span>` : ""}${r.retries ? ` <span class="pill warn">重试 ${esc(r.retries)}</span>` : ""}${r.compact ? ` <span class="pill accent">compact</span>` : ""}${r.error ? `<div class="cell-sub">${esc(r.error)}</div>` : ""}${attemptHtml}${r.decision ? `<div class="cell-sub mono decision-line" title="${esc(r.decision)}">${esc(r.decision)}</div>` : ""}</td>
    </tr>`;
  }).join("");
  return `<div class="table-wrap"><table class="data-table">
    <thead><tr>
      <th scope="col">时间</th><th scope="col">应用</th><th scope="col">供应商 / 账号</th><th scope="col">模型</th>
      <th scope="col" class="num" title="本地单价估算">成本 <span class="est-tag">估算</span></th><th scope="col" class="num">新增输入</th><th scope="col" class="num">输出</th>
      <th scope="col" class="num">缓存命中</th><th scope="col" class="num">速度</th><th scope="col" class="num">首字</th><th scope="col">状态</th>
    </tr></thead>
    <tbody>${body}</tbody>
  </table></div>`;
}

function renderDataPanel() {
  const bd = state.usage?.breakdown || {};
  const tabs = [
    { id: "logs", label: "请求日志", count: state.requests?.requests?.length || 0 },
    { id: "providers", label: "供应商", count: (bd.providers || []).length },
    { id: "models", label: "模型", count: (bd.models || []).length },
    { id: "apps", label: "应用", count: (bd.apps || []).length },
  ];
  const tab = tabs.some((t) => t.id === state.tableTab) ? state.tableTab : "logs";
  let body = "";
  if (tab === "logs") body = renderLogTable();
  else if (tab === "providers") body = renderBreakdownTable(bd.providers || [], "providers");
  else if (tab === "models") body = renderBreakdownTable(bd.models || [], "models");
  else body = renderBreakdownTable(bd.apps || [], "apps");
  return `<section class="panel data-panel">
    <div class="table-tabs" role="tablist">
      ${tabs.map((t) => `<button class="table-tab ${tab === t.id ? "active" : ""}" type="button" data-table-tab="${t.id}">${t.label}<span class="count">${fmtNum(t.count)}</span></button>`).join("")}
    </div>
    ${body}
  </section>`;
}

function apiBaseUrl() {
  const srv = state.overview?.server || {};
  let host = srv.host || "127.0.0.1";
  if (host === "0.0.0.0" || host === "::") host = "127.0.0.1";
  return `http://${host}:${srv.port || 15723}/v1`;
}

function onboardingDismissed() {
  try { return localStorage.getItem("tierbend-onboarding-dismissed") === "1"; } catch { return false; }
}


function onboardingHtml() {
  const ov = state.overview;
  if (!ov) return "";
  const total = Number(ov.summary_all?.requests) || 0;
  const successful = Number(ov.summary_all?.ok) || 0;
  const hasAccounts = activeAccounts().length > 0;
  const data = state.agentsData;
  const aggs = agentAggList(data || {});
  const hasRoute = aggs.some((g) => (g.enabled_models || []).length > 0);
  const connected = (data?.agents || []).some((a) => a.enabled && agentPoolReady(a, data));
  const firstUse = !successful && !onboardingDismissed();
  if (!firstUse) {
    return hasAccounts ? "" : `<div class="notice warn onboarding-warn"><span><strong>资源池尚未配置可用账号</strong> · 网关已启动，但池内模型无法通过尚未启用的账号调用。</span><button class="btn small primary" type="button" data-action="goto" data-view="providers">配置供应商</button></div>`;
  }
  const step = !hasAccounts ? 0 : !hasRoute ? 1 : !connected ? 2 : 3;
  const steps = [
    { title: "添加供应商", body: "填写 API Key，确认账号已启用。", done: hasAccounts },
    { title: "选择聚合", body: hasRoute ? "默认聚合已准备好，可直接使用或自定义。" : "聚合需要包含已启用账号的模型路由。", done: hasRoute },
    { title: "接入 Agent", body: "选择聚合及子模型，预览并确认写入配置。", done: connected },
    { title: "验证首次请求", body: total ? "尚未有成功请求，查看日志排查。" : "从客户端发送一次请求，确认运行结果。", done: false }
  ];
  const targets = ["providers", "aggregations", "agents"];
  const labels = ["配置供应商", "配置聚合", "接入 Agent"];
  const action = step === 3
    ? `<button class="btn primary" type="button" data-action="refresh">刷新请求结果</button>`
    : `<button class="btn primary" type="button" data-action="goto" data-view="${targets[step]}">${labels[step]}</button>`;
  return `<section class="panel onboarding-card">
    <div class="onboarding-head"><div><span class="ob-kicker">首次接入</span><h2>开始使用 Tierbend</h2><span class="section-meta">网关、套餐池、客户端和请求验证，逐步就绪。</span></div><button class="btn small ghost" type="button" data-action="dismiss-onboarding">不再显示</button></div>
    <ol class="onboarding-steps ob-progress">${steps.map((item,i)=> `<li class="${item.done ? "done" : i===step ? "current" : "pending"}"><span class="ob-index">${item.done ? "✓" : i+1}</span><div class="ob-step-body"><strong>${item.title}</strong><span>${item.body}</span></div></li>`).join("")}</ol>
    <div class="ob-primary"><div><strong>${steps[step].title}</strong><span class="section-meta">${step === 3 ? "也可手动配置兼容客户端：" : "完成当前步骤后继续。"}</span>${step>=2 ? `<span class="ob-manual"><code>${esc(apiBaseUrl())}</code> <button class="btn small ghost" type="button" data-copy="${esc(apiBaseUrl())}">复制地址</button><button class="btn small ghost" type="button" data-action="goto" data-view="settings">手动配置</button></span>` : ""}</div>${action}</div>
  </section>`;
}

function overviewParts() {
  const empty = state.overview && !(Number(state.overview.summary_all?.requests) || 0);
  const hasAccounts = activeAccounts().length > 0;
  return {
    "onboarding-slot": onboardingHtml(),
    "quota-slot": empty && !hasAccounts ? "" : renderQuota(),
    "filter-slot": empty ? "" : renderFilterRow(),
    "usage-slot": empty ? "" : renderUsagePanel(),
    "data-slot": empty && !onboardingDismissed() ? "" : renderDataPanel()
  };
}
function renderOverview() {
  return Object.entries(overviewParts()).map(([id, html]) => `<div id="${id}" class="slot" ${html ? "" : "hidden"}>${html}</div>`).join("");
}
function patchOverviewSlots() {
  if (currentView() !== "overview") return;
  for (const [id, html] of Object.entries(overviewParts())) {
    const el = document.getElementById(id);
    if (el) { el.innerHTML = html; el.hidden = !html; }
  }
}

// ---------------- providers ----------------

function providerAccountsOverview(provider) {
  return (state.overview?.accounts || []).filter((a) => a.provider === provider.name);
}

function wireModeLabel(w) {
  return w === "chat" ? "Chat Completions" : "Responses";
}
function authModeLabel(a) {
  if (a === "x-api-key") return "x-api-key";
  if (a === "none") return "无鉴权";
  return "Bearer";
}
function proxyModeLabel(p) {
  if (p === "auto") return t("自动");
  if (p === "direct") return t("直连");
  if (p === "proxy") return t("仅代理");
  return t("继承全局");
}
function providerModeBadges(p) {
  const wireHint = p.wire === "chat"
    ? "请求协议：Chat Completions（/chat/completions）"
    : "请求协议：Responses（/responses）";
  const authHint = p.auth === "x-api-key"
    ? "鉴权方式：请求头 x-api-key（Anthropic 风格）"
    : p.auth === "none"
      ? "鉴权方式：不携带密钥"
      : "鉴权方式：Authorization: Bearer <API Key>";
  const proxyHint = p.proxy === "auto"
    ? "网络路径：自动选择（默认直连，失败时尝试本地代理）"
    : p.proxy === "direct"
      ? "网络路径：始终直连，不走代理"
      : p.proxy === "proxy"
        ? "网络路径：优先使用本地代理，不可用时回退直连"
        : "网络路径：继承全局代理配置";
  return `<span class="provider-modes" aria-label="接入模式">
    <span class="mode-chip" title="${esc(wireHint)}"><span class="mode-chip-k">协议</span><span class="mode-chip-v">${esc(wireModeLabel(p.wire))}</span></span>
    <span class="mode-chip" title="${esc(authHint)}"><span class="mode-chip-k">鉴权</span><span class="mode-chip-v">${esc(authModeLabel(p.auth))}</span></span>
    <span class="mode-chip" title="${esc(proxyHint)}"><span class="mode-chip-k">网络</span><span class="mode-chip-v">${esc(proxyModeLabel(p.proxy))}</span></span>
  </span>`;
}

function accountRowHtml(acc, snap) {
  const st = stateLabel(snap?.state || "idle");
  const sc = stateCls(snap?.state || "idle");
  const q = snap?.quota;
  const zc = zoneCls(q?.zone || "free");
  const activeCount = Number(snap?.active) || 0;
  const maxConc = Number(snap?.max_concurrency) || 0;
  const busyPill = activeCount > 0
    ? `<span class="pill info" title="当前占用 / 并发槽位">并发 ${activeCount}/${maxConc || "-"}</span>`
    : "";
  const zonePill = q && q.zone && q.zone !== "normal"
    ? `<span class="pill ${zc}" title="正常=可正常调度；硬保留=停止新请求；免费=未计量通道">${zoneLabel(q.zone)}</span>`
    : "";
  const actions = [
    snap?.state === "cooldown" ? `<button class="btn small ghost" type="button" data-action="clear-cooldown" data-account="${esc(acc.name)}">清冷却</button>` : "",
    `<button class="btn small ghost" type="button" data-action="toggle-account" data-account="${esc(acc.name)}" data-enable="${snap?.state === "disabled" ? "true" : "false"}">${snap?.state === "disabled" ? "启用" : "停用"}</button>`,
  ].filter(Boolean).join("");
  return `<div class="account-row">
    <div class="account-main">
      <div class="account-top">
        <span class="account-name">${esc(acc.name)}</span>
        <span class="pill ${sc}">${esc(st)}</span>
        ${busyPill}
        ${zonePill}
        ${snap?.disabled_reason ? `<span class="pill neutral">${esc(snap.disabled_reason)}</span>` : ""}
      </div>
    </div>
    <div class="account-actions">${actions}</div>
  </div>`;
}

function providerMarkHtml(p) {
  const file = providerIconFile(p);
  if (file) {
    return `<span class="provider-mark provider-mark-logo" aria-hidden="true"><img src="/logos/${file}" alt="" width="20" height="20" loading="lazy"></span>`;
  }
  return `<span class="provider-mark">${esc((p.name || "?").slice(0, 1).toUpperCase())}</span>`;
}

function renderProviders() {
  const providers = state.config?.providers || [];
  const activeCards = [];
  const inactive = [];
  for (const p of providers) {
    const snaps = providerAccountsOverview(p);
    const byName = Object.fromEntries(snaps.map((a) => [a.name, a]));
    const all = p.accounts || [];
    const active = all.filter((a) => byName[a.name]?.state !== "disabled");
    const disabled = all.filter((a) => byName[a.name]?.state === "disabled");
    if (!active.length) {
      inactive.push(`<div class="disabled-provider-row">
        ${providerMarkHtml(p)}
        <div class="dp-copy">
          <div class="dp-title"><span>${esc(p.name)}</span>${providerModeBadges(p)}</div>
          <div class="provider-url" style="padding:0">${esc(p.base_url)}</div>
        </div>
        <button class="btn small ghost" type="button" data-action="edit-provider" data-provider="${esc(p.name)}">编辑</button>
      </div>`);
      continue;
    }
    const activeRows = active.map((a) => accountRowHtml(a, byName[a.name])).join("");
    const disabledRows = disabled.map((a) => accountRowHtml(a, byName[a.name])).join("");
    activeCards.push(`<section class="panel provider-card">
      <div class="provider-head">
        <div class="provider-title">
          ${providerMarkHtml(p)}
          <h2>${esc(p.name)}</h2>
          ${providerModeBadges(p)}
        </div>
        <button class="btn small ghost" type="button" data-action="edit-provider" data-provider="${esc(p.name)}">编辑</button>
      </div>
      <div class="provider-url">${esc(p.base_url)}${p.usage_url ? ` · 用量接口 ${esc(p.usage_url)}` : ""}</div>
      <div class="account-list">${activeRows}</div>
      ${disabled.length ? `<details class="disabled-accounts"><summary>已停用 ${disabled.length} 个账号</summary><div>${disabledRows}</div></details>` : ""}
    </section>`);
  }
  const warnings = state.overview?.warnings?.duplicate_keys || [];
  const warnHtml = warnings.map((w) => `<div class="notice warn">重复密钥 ${esc(w.key_masked || "")}：${(w.accounts || []).map((a) => esc(a.name)).join("、")} 共享同一份额度，会被重复计入额度池；请合并账号或只保留一个计量 Key。</div>`).join("");
  return `<div id="providers-slot" class="view-slot"><div class="page-head-row">
      <span class="section-meta">${providers.length} 个供应商 · 仅展示启用账号</span>
      <button class="btn primary" type="button" data-action="add-provider">添加供应商</button>
    </div>
    ${warnHtml}
    ${inactive.length ? `<details class="panel disabled-providers"><summary>已停用供应商 ${inactive.length} 个</summary><div class="disabled-provider-list">${inactive.join("")}</div></details>` : ""}
    <div class="providers-list">${activeCards.join("") || `<section class="panel"><div class="empty">暂无启用供应商</div></section>`}</div></div>`;
}

function periodOptions(current) {
  const opts = [
    [2592000, "月"],
    [604800, "周"],
    [86400, "日"],
  ];
  const cur = Number(current) || 2592000;
  if (!opts.some(([v]) => v === cur)) opts.push([cur, `${Math.round(cur / 86400)} 天`]);
  return opts.map(([v, label]) => `<option value="${v}" ${v === cur ? "selected" : ""}>${label}</option>`).join("");
}

const PRESET_GROUPS = [
  { id: "all", label: "全部", hint: "" },
  { id: "model", label: "模型厂商", hint: "原生模型厂商，协议与用量接口最完整" },
  { id: "third_party", label: "第三方平台", hint: "API 聚合 / 中转与编程订阅平台" },
  { id: "cloud", label: "云服务商", hint: "云厂商托管的模型平台" },
];
const PRESET_GROUP_LABEL = Object.fromEntries(PRESET_GROUPS.map((g) => [g.id, g.label]));
const PRESET_SECTION_ORDER = ["model", "third_party", "cloud"];
const PRESET_ICON_TONES = [
  ["#eef1ff", "#4f46e5"],
  ["#e6f7f4", "#0f766e"],
  ["#fff4e5", "#b45309"],
  ["#f3e8ff", "#7e22ce"],
  ["#e0f2fe", "#0369a1"],
  ["#fef2f2", "#b91c1c"],
  ["#ecfdf5", "#047857"],
  ["#f5f3ff", "#5b21b6"],
];
// 真实品牌图标（来源：CC Switch MIT 仓库 src/icons/extracted，随程序内嵌，无运行时依赖）
const PROVIDER_ICON_FILES = {
  deepseek: "provider-deepseek.svg",
  "opencode-go": "provider-opencode-go.svg",
  openai: "provider-openai.svg",
  zhipu: "provider-zhipu.svg",
  kimi: "provider-kimi.svg",
  minimax: "provider-minimax.svg",
  siliconflow: "provider-siliconflow.svg",
  openrouter: "provider-openrouter.svg",
  stepfun: "provider-stepfun.svg",
  "xiaomi-mimo": "provider-xiaomi-mimo.svg",
  volcengine: "provider-volcengine.png",
  "ollama-cloud": "provider-ollama-cloud.svg",
  ppio: "provider-ppio.svg",
  qwen: "provider-qwen.svg",
  novita: "provider-novita.svg",
  anthropic: "provider-anthropic.svg",
  "github-copilot": "provider-github-copilot.svg",
  "command-code": "provider-command-code.svg",
  "88api": "provider-88api.png",
};

function providerIconFile(input) {
  const rawNames = typeof input === "string" ? [input] : [input?.id, input?.preset, input?.name].filter(Boolean);
  const names = rawNames.map((s) => String(s).trim().toLowerCase()).filter(Boolean);
  for (const n of names) {
    if (PROVIDER_ICON_FILES[n]) return PROVIDER_ICON_FILES[n];
    const preset = providerPresets().find((p) => String(p.id || "").toLowerCase() === n || String(p.name || "").toLowerCase() === n);
    if (preset && PROVIDER_ICON_FILES[preset.id]) return PROVIDER_ICON_FILES[preset.id];
  }
  for (const n of names) {
    const slug = n.replace(/\s+/g, "-");
    const key = Object.keys(PROVIDER_ICON_FILES).find((k) => k.length >= 4 && (slug === k || slug.includes(k) || k.includes(slug)));
    if (key) return PROVIDER_ICON_FILES[key];
  }
  return "";
}
const REASONING_EFFORT_OPTIONS = [
  ["none", "none（关闭）"],
  ["minimal", "minimal"],
  ["low", "low"],
  ["medium", "medium"],
  ["high", "high"],
  ["xhigh", "xhigh"],
  ["max", "max"],
  ["ultra", "ultra"],
];
const providerUi = { editing: false, name: "", step: "pick", presetId: null, category: "all", query: "", modelOptions: [], modelValue: "", modelMenuOpen: false, modelFetching: false, billingMode: "", billingOptions: [] };

function providerBillingOptions(preset, cfgProvider = null) {
  if (Array.isArray(preset?.billing_options) && preset.billing_options.length) return preset.billing_options;
  if (cfgProvider) {
    const base = String(cfgProvider.base_url || "").toLowerCase();
    const name = String(cfgProvider.name || "").toLowerCase();
    const stored = presetById(cfgProvider.preset || "");
    if (Array.isArray(stored?.billing_options) && stored.billing_options.length) return stored.billing_options;
    if (base.includes("opencode.ai") || name.includes("opencode")) {
      const op = presetById("opencode-go");
      if (Array.isArray(op?.billing_options) && op.billing_options.length) return op.billing_options;
    }
  }
  return [];
}

function normalizedBillingMode(raw, options) {
  const id = String(raw || "").trim().toLowerCase();
  if (options.some((o) => o.id === id)) return id;
  return options[0]?.id || "";
}

function providerPresets() {
  return (state.presets?.presets || []).filter(
    (p) => String(p?.quota?.kind || "") !== "official_login_only"
  );
}

function presetById(id) {
  return providerPresets().find((p) => p.id === id) || null;
}

function presetCategory(p) {
  return ["model", "third_party", "cloud"].includes(p?.category) ? p.category : "third_party";
}

function presetDomain(p) {
  const eps = p?.endpoints || {};
  for (const value of Object.values(eps)) {
    if (typeof value !== "string" || !value) continue;
    try {
      const host = new URL(value.replace(/\{[^}]+\}/g, "example")).hostname.replace(/^www\./, "");
      if (host) return host;
    } catch { /* ignore */ }
  }
  const qEndpoint = p?.quota?.endpoint;
  if (typeof qEndpoint === "string" && /^https?:\/\//i.test(qEndpoint)) {
    try { return new URL(qEndpoint).hostname.replace(/^www\./, ""); } catch { /* ignore */ }
  }
  if (p?.id === "88api") return "88api.ai";
  return p?.id || "";
}

function presetQuotaMeta(p) {
  const kind = String(p?.quota?.kind || "");
  if (Array.isArray(p?.billing_options) && p.billing_options.length > 1) {
    return { label: "套餐 / 余额", tone: "plan", hint: "支持套餐与余额两种计费方式，可在添加时选择" };
  }
  if (kind === "coding_plan" || kind === "coding_plan_volc_openapi") {
    return { label: "套餐额度", tone: "plan", hint: "固定周期套餐配额（5 小时 / 周 / 月），可自动查询剩余额度" };
  }
  if (kind === "token_plan_and_balance") {
    return { label: "套餐 / 按量计费", tone: "plan", hint: "同时支持套餐配额与按量计费两种扣费方式" };
  }
  if (kind === "org_cost_api" || kind === "org_usage_api") {
    return { label: "按量计费", tone: "balance", hint: "按实际调用计费；普通 API Key 只统计本地请求用量" };
  }
  if (kind === "official_login_only") {
    return { label: "不可接入", tone: "warn", hint: "仅支持官方 OAuth 登录，无法作为 API Key 加入聚合池" };
  }
  return { label: "按量计费", tone: "balance", hint: "按实际调用计费，没有周期套餐配额；只统计本地请求用量" };
}

function presetMatches(p, query) {
  const tokens = String(query || "").trim().toLowerCase().split(/\s+/).filter(Boolean);
  if (!tokens.length) return true;
  const hay = [
    p.id,
    p.name,
    presetDomain(p),
    ...(p.keywords || []),
    p.notes || "",
    p.quota?.note || "",
  ].join(" ").toLowerCase();
  return tokens.every((t) => hay.includes(t));
}

function presetTone(p) {
  let sum = 0;
  for (const ch of String(p?.id || "custom")) sum = (sum * 31 + ch.charCodeAt(0)) % 9973;
  return PRESET_ICON_TONES[sum % PRESET_ICON_TONES.length];
}

function presetIconHtml(p) {
  const file = providerIconFile(p);
  if (file) {
    return `<span class="preset-icon preset-icon-logo" aria-hidden="true"><img src="/logos/${file}" alt="" width="22" height="22" loading="lazy"></span>`;
  }
  const [bg, fg] = p ? presetTone(p) : ["#f1f3f7", "#6b7280"];
  const initial = p ? Array.from(String(p.name || p.id || "?").trim())[0] || "?" : "+";
  return `<span class="preset-icon" style="background:${bg};color:${fg}" aria-hidden="true">${esc(initial.toUpperCase())}</span>`;
}

function customPresetIconHtml() {
  return `<span class="preset-icon preset-icon-custom" aria-hidden="true">
    <svg viewBox="0 0 24 24" width="16" height="16"><path d="M4 7h10M18 7h2M4 12h2M10 12h10M4 17h6M14 17h6M14 7a2 2 0 1 1-4 0 2 2 0 0 1 4 0ZM10 12a2 2 0 1 1-4 0 2 2 0 0 1 4 0ZM14 17a2 2 0 1 1-4 0 2 2 0 0 1 4 0Z"/></svg>
  </span>`;
}

function presetCardHtml(p, selected = false) {
  const meta = presetQuotaMeta(p);
  const domain = presetDomain(p);
  const models = Array.isArray(p.models) ? p.models.length : 0;
  const unsupported = String(p?.quota?.kind || "") === "official_login_only";
  const detail = unsupported
    ? "仅 OAuth 登录，不支持 API Key 接入"
    : `${domain}${models ? ` · ${models} 个模型` : ""}`;
  return `<button class="preset-card ${selected ? "selected" : ""} ${unsupported ? "unavailable" : ""}" type="button" ${unsupported ? "disabled" : `data-action="preset-pick" data-preset="${esc(p.id)}"`} aria-label="${esc(p.name)}" aria-description="${esc(`${detail}；${meta.hint || ""}`)}" title="${esc(meta.hint || "")}">
    ${presetIconHtml(p)}
    <span class="preset-card-copy">
      <span class="preset-card-name">${esc(p.name)}</span>
      <span class="preset-card-detail">${esc(detail)}</span>
    </span>
    <span class="preset-tag ${meta.tone}" title="${esc(meta.hint || "")}">${esc(meta.label)}</span>
  </button>`;
}

function customPresetCardHtml() {
  return `<button class="preset-card" type="button" data-action="preset-pick" data-preset="custom" aria-label="自定义配置" aria-description="手动填写协议、请求地址与 API Key">
    ${customPresetIconHtml()}
    <span class="preset-card-copy">
      <span class="preset-card-name">自定义配置</span>
      <span class="preset-card-detail">手动填写协议、请求地址与 API Key</span>
    </span>
  </button>`;
}

function presetPickerState() {
  const matched = providerPresets().filter((p) => presetMatches(p, providerUi.query));
  return { matched };
}

function presetCatsHtml(matched) {
  const searching = Boolean(providerUi.query.trim());
  const visibleGroups = PRESET_GROUPS.filter((g) => g.id === "all" || providerPresets().some((p) => presetCategory(p) === g.id));
  return visibleGroups.map((g) => {
    const count = g.id === "all" ? matched.length : matched.filter((p) => presetCategory(p) === g.id).length;
    const active = providerUi.category === g.id;
    const dim = searching && count === 0 && !active;
    return `<button class="preset-cat ${active ? "active" : ""} ${dim ? "dim" : ""}" type="button" data-action="preset-category" data-category="${g.id}" aria-pressed="${active}">
      <span>${g.label}</span><span class="preset-cat-count">${count}</span>
    </button>`;
  }).join("");
}

function presetResultsHtml(matched) {
  const query = providerUi.query.trim();
  const empty = `<div class="preset-empty">
    <strong>${query ? `没有找到“${esc(query)}”` : "暂无预设"}</strong>
    <span>可以直接使用自定义配置，手动填写协议、地址与密钥。</span>
    <button class="btn small" type="button" data-action="preset-pick" data-preset="custom">使用自定义配置</button>
  </div>`;
  if (!matched.length) return empty;
  if (providerUi.category === "all") {
    const sections = PRESET_SECTION_ORDER.map((gid) => {
      const items = matched.filter((p) => presetCategory(p) === gid);
      if (!items.length) return "";
      return `<section class="preset-section">
        <h3>${PRESET_GROUP_LABEL[gid]}</h3>
        <div class="preset-grid">${items.map((p) => presetCardHtml(p)).join("")}</div>
      </section>`;
    }).join("");
    return `<section class="preset-section preset-custom-section"><div class="preset-grid">${customPresetCardHtml()}</div></section>${sections}`;
  }
  const items = matched.filter((p) => presetCategory(p) === providerUi.category);
  if (!items.length) return empty;
  const hint = PRESET_GROUPS.find((g) => g.id === providerUi.category)?.hint;
  return `${hint ? `<p class="preset-group-hint">${esc(hint)}</p>` : ""}
    <div class="preset-grid">${customPresetCardHtml()}${items.map((p) => presetCardHtml(p)).join("")}</div>`;
}

function renderPresetPicker() {
  const { matched } = presetPickerState();
  return `<div class="preset-picker">
    <div class="preset-search-row">
      <div class="preset-search-box">
        <svg class="preset-search-icon" viewBox="0 0 24 24" aria-hidden="true"><circle cx="11" cy="11" r="7"/><path d="m20 20-3.2-3.2"/></svg>
        <input id="pf-preset-search" class="preset-search-input" type="search" value="${esc(providerUi.query)}" placeholder="搜索名称或网址，例如 kimi、智谱、openrouter" autocomplete="off" spellcheck="false" aria-label="搜索预设供应商">
        <button class="preset-search-clear" id="pf-preset-search-clear" type="button" data-action="preset-search-clear" aria-label="清空搜索" ${providerUi.query ? "" : "hidden"}>×</button>
      </div>
    </div>
    <div class="preset-picker-main">
      <nav class="preset-sidebar" id="pf-preset-cats" aria-label="预设分类">${presetCatsHtml(matched)}</nav>
      <div class="preset-results" id="pf-preset-results">${presetResultsHtml(matched)}</div>
    </div>
  </div>`;
}

function updatePresetPickerDom() {
  const { matched } = presetPickerState();
  const cats = $("#pf-preset-cats");
  const results = $("#pf-preset-results");
  const clear = $("#pf-preset-search-clear");
  if (cats) cats.innerHTML = presetCatsHtml(matched);
  if (results) results.innerHTML = presetResultsHtml(matched);
  if (clear) clear.hidden = !providerUi.query;
}

function presetBarHtml(preset) {
  const isCustom = !preset;
  const meta = preset ? presetQuotaMeta(preset) : null;
  const detail = isCustom
    ? "手动填写协议、请求地址与 API Key"
    : `${presetDomain(preset)} · 已预填配置，可按需调整`;
  return `<div class="preset-bar">
    ${isCustom ? customPresetIconHtml() : presetIconHtml(preset)}
    <div class="preset-bar-copy">
      <div class="preset-bar-name">${esc(isCustom ? "自定义配置" : preset.name)}${meta ? `<span class="preset-tag ${meta.tone}" title="${esc(meta.hint || "")}">${esc(meta.label)}</span>` : ""}</div>
      <div class="preset-bar-detail">${esc(detail)}</div>
    </div>
    <button class="btn small" type="button" data-action="provider-change-preset">更换预设</button>
  </div>`;
}

function accountEditHtml(a = {}) {
  const quota = a.quota || null;
  const mult = quota?.model_multipliers
    ? Object.entries(quota.model_multipliers).map(([k, v]) => `${k}=${v}`).join("\n")
    : "";
  const proxy = a.proxy || "";
  const conc = Math.min(6, Math.max(1, Number(a.max_concurrency) || 3));
  const th = (key, label) => `<label class="field"><span>${label}</span><input data-field="${key}" type="number" min="0" max="1" step="0.01" value="${quota?.[key] != null ? esc(quota[key]) : ""}" placeholder="继承全局"></label>`;
  return `<div class="account-edit">
    <div class="account-edit-head">
      <span class="account-edit-title">账号</span>
      <button class="btn small ghost" type="button" data-action="account-remove">移除</button>
    </div>
    <div class="account-core-grid">
      <label class="field"><span>API Key</span><input data-field="api_key" type="password" autocomplete="off" placeholder="${a.has_key ? "已配置，留空保持不变" : "粘贴 API Key（必填）"}"></label>
      <label class="field"><span>账号名称</span><input data-field="name" type="text" value="${esc(a.name || "")}" placeholder="如 deepseek-1" required></label>
      <label class="field account-concurrency"><span>并发槽位 <output data-concurrency-out>${conc}</output></span><input data-field="max_concurrency" type="range" min="1" max="6" step="1" value="${conc}" aria-label="并发槽位（1-6）"></label>
    </div>
    <details class="account-more">
      <summary>高级账号设置</summary>
      <div class="account-edit-grid">
        <label class="field"><span>环境变量名</span><input data-field="api_key_env" type="text" value="${esc(a.api_key_env || "")}" placeholder="可选，如 DEEPSEEK_KEY"></label>
        <label class="field"><span>权重</span><input data-field="weight" type="number" min="0.01" step="any" value="${Number(a.weight) || 1}"></label>
        <label class="field"><span>账号代理</span><select data-field="proxy">
          <option value="" ${!proxy ? "selected" : ""}>继承供应商</option>
          <option value="auto" ${proxy === "auto" ? "selected" : ""}>自动</option>
          <option value="direct" ${proxy === "direct" ? "selected" : ""}>直连</option>
          <option value="proxy" ${proxy === "proxy" ? "selected" : ""}>仅代理</option>
        </select></label>
        <label class="field"><span>额度</span><input data-field="quota_limit" type="number" min="0" step="any" value="${quota ? Number(quota.limit) : 0}" title="0 表示免费/未计量"></label>
        <label class="field"><span>周期</span><select data-field="quota_period_seconds">${periodOptions(quota?.period_seconds)}</select></label>
        <label class="field"><span>结算延迟(s)</span><input data-field="quota_settle_seconds" type="number" min="0" step="1" value="${quota ? Number(quota.settle_seconds ?? 30) : 30}"></label>
        <label class="field"><span>重置锚点</span><input data-field="quota_reset_at" type="text" value="${esc(quota?.reset_at || "")}" placeholder="RFC3339，可留空"></label>
        ${th("hard_floor", "硬底阈值")}
        <label class="field"><span>RPM</span><input data-field="rpm" type="number" min="0" step="any" value="${a.rate_limit?.rpm ?? ""}"></label>
        <label class="field"><span>TPM</span><input data-field="tpm" type="number" min="0" step="any" value="${a.rate_limit?.tpm ?? ""}"></label>
      </div>
      <label class="field"><span>模型倍率（每行 模型=倍率）</span><textarea data-field="quota_model_multipliers" rows="2" placeholder="example-model=1.0">${esc(mult)}</textarea></label>
    </details>
  </div>`;
}

function routeLineInfo(line) {
  const t = String(line || "").trim();
  if (!t || t.startsWith("#")) return null;
  const idx = t.indexOf("=");
  let alias = t;
  let upstream = t;
  let extras = [];
  if (idx > 0) {
    alias = t.slice(0, idx).trim();
    const rest = t.slice(idx + 1).split(",").map((x) => x.trim()).filter(Boolean);
    upstream = rest[0] || "";
    extras = rest.slice(1);
  } else if (idx === 0) {
    return null;
  } else {
    const parts = t.split(",").map((x) => x.trim()).filter(Boolean);
    alias = parts[0] || "";
    upstream = parts[0] || "";
    extras = parts.slice(1);
  }
  return alias && upstream ? { alias, upstream, extras } : null;
}

function mergeModelOptions(options) {
  const seen = new Set();
  const out = [];
  for (const raw of options) {
    const line = String(raw || "").trim();
    if (!line || seen.has(line)) continue;
    seen.add(line);
    out.push(line);
  }
  return out;
}

function modelOptionLabel(line) {
  const info = routeLineInfo(line);
  if (!info) return line;
  if (info.alias && info.upstream && info.alias !== info.upstream) return `${info.alias}  ←  ${info.upstream}`;
  return info.alias || info.upstream || line;
}

function modelPendingHtml() {
  const line = providerUi.modelValue || "";
  if (!line) return `<span class="model-pending-empty">尚未选择模型：点击「模型列表」单选一个模型</span>`;
  const info = routeLineInfo(line);
  const label = info
    ? (info.alias && info.upstream && info.alias !== info.upstream ? `${info.alias} ← ${info.upstream}` : info.alias || info.upstream)
    : line;
  return `<span class="model-chip" title="${esc(line)}">
    <span class="model-chip-name mono">${esc(label)}</span>
    <button class="model-chip-remove" type="button" data-action="clear-model" aria-label="移除模型 ${esc(label)}">×</button>
  </span>`;
}

function modelMenuHtml() {
  const options = providerUi.modelOptions || [];
  const selected = providerUi.modelValue || "";
  const list = options.length
    ? `<div class="model-menu-list" role="listbox" aria-label="模型列表">${options.map((line) => {
        const label = modelOptionLabel(line);
        const active = line === selected;
        return `<button class="model-option ${active ? "selected" : ""}" type="button" role="option" aria-selected="${active}" data-action="select-model" data-model="${esc(line)}">
          <span class="mono">${esc(label)}</span>
          ${active ? `<svg viewBox="0 0 24 24" aria-hidden="true"><path d="m5 12 5 5 9-10"/></svg>` : ""}
        </button>`;
      }).join("")}</div>`
    : `<div class="model-menu-empty">暂无可选模型，先点击「获取模型列表」或手动输入模型名</div>`;
  return `${list}
    <div class="model-menu-custom">
      <input id="pf-model-custom" type="text" placeholder="手动输入模型名，例如 example-model" autocomplete="off" spellcheck="false" aria-label="手动输入模型名">
      <button class="btn small" type="button" data-action="add-custom-model">添加</button>
    </div>`;
}

function updateModelPickerDom() {
  const pending = $("#pf-model-pending");
  if (pending) pending.innerHTML = modelPendingHtml();
  const menu = $("#pf-model-menu");
  if (menu) {
    menu.innerHTML = modelMenuHtml();
    menu.hidden = !providerUi.modelMenuOpen;
  }
  const trigger = $("#pf-model-trigger");
  if (trigger) trigger.setAttribute("aria-expanded", providerUi.modelMenuOpen ? "true" : "false");
  const count = $("#pf-model-count");
  if (count) count.textContent = `${(providerUi.modelOptions || []).length} 个可选`;
  const hidden = $("#pf-model-value");
  if (hidden) hidden.value = providerUi.modelValue || "";
  const fetchBtn = $("#pf-fetch-models");
  if (fetchBtn) {
    fetchBtn.disabled = Boolean(providerUi.modelFetching);
    fetchBtn.textContent = providerUi.modelFetching ? "获取中…" : "获取模型列表";
  }
}

function parseHeaderLines(text) {
  const headers = {};
  for (const line of String(text || "").split(/\r?\n/)) {
    const t = line.trim();
    if (!t) continue;
    const idx = t.indexOf(":");
    if (idx <= 0) throw new Error(`请求头格式错误：${t}（应为 Name: value）`);
    headers[t.slice(0, idx).trim()] = t.slice(idx + 1).trim();
  }
  return headers;
}

function collectModelFetchPayload() {
  const dialog = $("#provider-dialog");
  const provider = dialog?.dataset.provider || "";
  const baseUrl = ($("#pf-base")?.value || "").trim();
  const auth = $("#pf-auth")?.value || "bearer";
  const proxy = $("#pf-proxy")?.value || "";
  const headers = parseHeaderLines($("#pf-headers")?.value || "");
  const accountRows = $$(".account-edit", $("#pf-accounts"));
  let apiKey = "";
  let account = "";
  for (const row of accountRows) {
    const name = ($('[data-field="name"]', row)?.value || "").trim();
    const key = ($('[data-field="api_key"]', row)?.value || "").trim();
    if (!account) account = name;
    if (key) {
      apiKey = key;
      if (name) account = name;
      break;
    }
  }
  return { provider, account, base_url: baseUrl, auth, api_key: apiKey, headers, proxy };
}

async function fetchProviderModels() {
  if (providerUi.modelFetching) return;
  let payload;
  try {
    payload = collectModelFetchPayload();
  } catch (err) {
    toast(err.message);
    return;
  }
  if (!payload.base_url) {
    toast("请先填写 Base URL（在高级设置中）");
    const adv = $(".provider-advanced");
    if (adv) adv.open = true;
    $("#pf-base")?.focus();
    return;
  }
  if (!payload.provider && payload.auth !== "none" && !payload.api_key && !Object.keys(payload.headers).length) {
    toast("请先填写 API Key 再获取模型列表");
    const keyInput = $('.account-edit [data-field="api_key"]', $("#pf-accounts"));
    if (keyInput) keyInput.focus();
    return;
  }
  providerUi.modelFetching = true;
  updateModelPickerDom();
  const status = $("#pf-model-status");
  if (status) status.textContent = "正在请求上游模型列表…";
  try {
    const res = await api("/api/providers/fetch-models", { method: "POST", body: JSON.stringify(payload) });
    const ids = (res.models || []).map((m) => (typeof m === "string" ? m : m?.id)).filter(Boolean);
    providerUi.modelOptions = mergeModelOptions([...providerUi.modelOptions, ...ids]);
    providerUi.modelFetching = false;
    providerUi.modelMenuOpen = true;
    updateModelPickerDom();
    if (status) status.textContent = ids.length ? `已获取 ${ids.length} 个模型，从「模型列表」下拉中选择` : "上游未返回模型，可手动输入模型名";
    if (!ids.length) toast("上游未返回模型");
  } catch (err) {
    providerUi.modelFetching = false;
    updateModelPickerDom();
    if (status) status.textContent = "";
    toast(`获取模型列表失败：${err.message}`);
  }
}

function addCustomModelFromInput() {
  const input = $("#pf-model-custom");
  const raw = (input?.value || "").trim();
  if (!raw) {
    toast("请输入模型名");
    input?.focus();
    return;
  }
  const info = routeLineInfo(raw);
  if (!info) {
    toast("模型名不合法，例如 deepseek-chat 或 别名 = 上游模型");
    return;
  }
  const line = raw.includes("=") || raw.includes(",") ? raw : info.alias;
  providerUi.modelOptions = mergeModelOptions([...providerUi.modelOptions, line]);
  providerUi.modelValue = line;
  providerUi.modelMenuOpen = false;
  updateModelPickerDom();
  $("#pf-model-trigger")?.focus();
}

function providerFormHtml({ editing, cfgProvider, preset }) {
  const eps = preset?.endpoints || {};
  const billingOptions = providerBillingOptions(preset, cfgProvider);
  const billingMode = normalizedBillingMode(
    editing ? (cfgProvider?.billing_mode || "") : (providerUi.billingMode || ""),
    billingOptions
  );
  providerUi.billingMode = billingMode;
  providerUi.billingOptions = billingOptions;
  const selectedBilling = billingOptions.find((o) => o.id === billingMode) || null;
  const addWire = selectedBilling?.wire || preset?.wire || "responses";
  const addBase = selectedBilling?.base_url
    || ((addWire === "responses" ? (eps.openai_responses || eps.openai_chat) : (eps.openai_chat || eps.openai_responses)) || eps.anthropic || "");
  const wire = editing ? (cfgProvider?.wire || "responses") : addWire;
  const baseUrl = editing ? (cfgProvider?.base_url || "") : addBase;
  const auth = editing ? (cfgProvider?.auth || "bearer") : (preset?.auth || "bearer");
  const proxy = cfgProvider?.proxy || "";
  const usageUrl = editing ? (cfgProvider?.usage_url || "") : (selectedBilling?.usage_url || preset?.usage_url || "");
  const headersObj = editing ? (cfgProvider?.headers || {}) : (preset?.headers || {});
  const headersText = Object.entries(headersObj).map(([k, v]) => `${k}: ${v}`).join("\n");
  const forwardHeaders = editing ? (cfgProvider?.forward_headers || []).join(", ") : (preset?.forward_headers || []).join(", ");
  const maxTokensParam = editing ? (cfgProvider?.max_tokens_param || "max_tokens") : "max_tokens";
  const supportsReasoning = editing ? (cfgProvider?.supports_reasoning_effort ?? true) : true;
  const reasoningLevels = editing
    ? (Array.isArray(cfgProvider?.reasoning_effort_levels) ? cfgProvider.reasoning_effort_levels : [])
    : (Array.isArray(preset?.reasoning_effort_levels) ? preset.reasoning_effort_levels : []);
  const effectiveReasoningLevels = editing
    ? (Array.isArray(cfgProvider?.effective_reasoning_effort_levels) ? cfgProvider.effective_reasoning_effort_levels : reasoningLevels)
    : reasoningLevels;
  const defaultReasoning = editing ? (cfgProvider?.default_reasoning_effort || "") : "";
  const inputIncludesCache = editing ? (cfgProvider?.input_includes_cache ?? true) : true;
  const presetModels = !editing && Array.isArray(preset?.models) ? preset.models : [];
  const existingRoutes = editing
    ? (state.config?.routes || []).flatMap((r) =>
        (r.targets || [])
          .filter((x) => x.provider === providerUi.name)
          .map((t) => {
            const base = r.alias === t.upstream_model ? r.alias : `${r.alias} = ${t.upstream_model}`;
            const priority = Number(t.priority);
            return priority && priority !== 1 ? `${base}, priority=${priority}` : base;
          })
      )
    : [];
  providerUi.modelOptions = mergeModelOptions([...existingRoutes, ...presetModels]);
  providerUi.modelValue = existingRoutes[0] || presetModels[0] || "";
  providerUi.modelMenuOpen = false;
  providerUi.modelFetching = false;
  const accounts = editing ? (cfgProvider?.accounts || []) : [];
  let matchedPreset = editing
    ? (presetById(cfgProvider?.preset) || presetById(cfgProvider?.name) || providerPresets().find((p) => p.name === cfgProvider?.name) || null)
    : preset;
  if (editing && !matchedPreset && billingOptions.length) {
    matchedPreset = providerPresets().find((p) => Array.isArray(p.billing_options) && p.billing_options.length) || null;
  }
  if (editing && matchedPreset) providerUi.presetId = matchedPreset.id;
  const quotaMeta = selectedBilling
    ? (selectedBilling.id === "balance"
        ? { label: "余额", tone: "balance", hint: selectedBilling.hint || "按量余额" }
        : { label: "套餐额度", tone: "plan", hint: selectedBilling.hint || "套餐额度" })
    : (matchedPreset ? presetQuotaMeta(matchedPreset) : null);
  const rawPresetNote = matchedPreset
    ? (matchedPreset.quota?.note || matchedPreset.notes || matchedPreset.source || "")
    : "填写可选的自定义用量接口；留空时仅按请求统计，OpenCode Go / DeepSeek 余额接口会自动识别。";
  const presetNote = String(rawPresetNote).replaceAll("CC Switch", "预设目录");
  const advancedOpen = false;
  const modelHint = "聚合模式下供应商一次只支持配置一种模型";
  const authLabel = auth === "x-api-key" ? "x-api-key" : auth === "none" ? "无鉴权" : "Bearer";
  const wireLabel = wire === "responses" ? "Responses" : "Chat Completions";
  const autoNote = baseUrl
    ? `${esc(wireLabel)} · ${esc(baseUrl)} · ${esc(authLabel)} 已自动配置，正常情况下无需修改`
    : "选择预设后会自动填入协议、地址与鉴权；自定义配置可展开高级设置填写";
  const billingHtml = billingOptions.length
    ? `<div class="field full billing-mode-field">
        <span>计费方式</span>
        <div class="seg-group billing-mode-group" role="radiogroup" aria-label="计费方式">
          ${billingOptions.map((opt) => `<button class="seg-btn ${billingMode === opt.id ? "active" : ""}" type="button" role="radio" aria-checked="${billingMode === opt.id}" data-action="billing-mode" data-billing-mode="${esc(opt.id)}" title="${esc(opt.hint || "")}">${esc(opt.label || opt.id)}</button>`).join("")}
        </div>
        <span class="field-hint">${esc(selectedBilling?.hint || billingOptions[0]?.hint || "")}</span>
        <input type="hidden" id="pf-billing-mode" value="${esc(billingMode)}">
      </div>` : "";
  const defaultName = editing ? (cfgProvider?.name || "") : (selectedBilling?.provider_name || preset?.id || "");
  return `<div class="provider-form-scroll">
    ${editing ? "" : presetBarHtml(preset)}
    <section class="form-section-card provider-primary-card">
      <div class="form-section-head">
        <h3>连接</h3>
        <span class="form-section-hint">${editing ? "留空 API Key 表示保持现有密钥" : "只需填写 API Key"}</span>
      </div>
      ${billingHtml}
      <div id="pf-accounts" class="account-edit-list">${accounts.map((a) => accountEditHtml(a)).join("") || accountEditHtml({ name: `${defaultName || "custom"}-1`, max_concurrency: 3 })}</div>
      <button class="btn small account-add-btn" type="button" data-action="account-add">+ 添加账号</button>
    </section>
    <section class="form-section-card">
      <div class="form-section-head">
        <h3>模型</h3>
        <span class="form-section-hint">${esc(modelHint)}</span>
      </div>
      <div class="model-picker">
        <div class="model-picker-toolbar">
          <button class="btn small" type="button" id="pf-fetch-models" data-action="fetch-models">获取模型列表</button>
          <button class="btn small model-picker-trigger" type="button" id="pf-model-trigger" data-action="toggle-model-menu" aria-haspopup="listbox" aria-expanded="false" aria-controls="pf-model-menu">
            <span>模型列表</span>
            <span class="model-picker-count" id="pf-model-count">${providerUi.modelOptions.length} 个可选</span>
            <svg class="collapse-chevron" viewBox="0 0 24 24" aria-hidden="true"><path d="m6 9 6 6 6-6"/></svg>
          </button>
        </div>
        <div id="pf-model-menu" class="model-menu" hidden>${modelMenuHtml()}</div>
        <input type="hidden" id="pf-model-value" value="${esc(providerUi.modelValue)}">
        <div class="model-pending" id="pf-model-pending" aria-live="polite">${modelPendingHtml()}</div>
        <p class="model-fetch-status" id="pf-model-status" role="status" aria-live="polite"></p>
      </div>
    </section>
    <details class="form-section-card form-collapse provider-advanced" ${advancedOpen ? "open" : ""}>
      <summary class="form-collapse-head">
        <span class="form-section-head">
          <h3>高级设置</h3>
          <span class="form-section-hint">协议、地址、鉴权、用量与请求头；正常情况无需修改</span>
        </span>
        <svg class="collapse-chevron" viewBox="0 0 24 24" aria-hidden="true"><path d="m6 9 6 6 6-6"/></svg>
      </summary>
      <div class="form-collapse-body provider-advanced-body">
        <div class="form-subhead">基础配置</div>
        <div class="form-grid">
          <label class="field"><span>供应商名称</span><input id="pf-name" type="text" value="${esc(defaultName)}" ${editing ? "readonly" : ""} required></label>
          <label class="field"><span>请求协议</span><select id="pf-wire">
            <option value="responses" ${wire === "responses" ? "selected" : ""}>Responses</option>
            <option value="chat" ${wire === "chat" ? "selected" : ""}>Chat Completions</option>
          </select></label>
          <label class="field full"><span>Base URL</span><input id="pf-base" type="url" value="${esc(baseUrl)}" placeholder="https://api.example.com/v1" required></label>
          <label class="field"><span>鉴权方式</span><select id="pf-auth">
            <option value="bearer" ${auth === "bearer" ? "selected" : ""}>Bearer（Authorization）</option>
            <option value="x-api-key" ${auth === "x-api-key" ? "selected" : ""}>x-api-key</option>
            <option value="none" ${auth === "none" ? "selected" : ""}>无鉴权</option>
          </select></label>
          <label class="field"><span>网络代理</span><select id="pf-proxy">
            <option value="" ${!proxy ? "selected" : ""}>继承全局</option>
            <option value="auto" ${proxy === "auto" ? "selected" : ""}>自动</option>
            <option value="direct" ${proxy === "direct" ? "selected" : ""}>直连</option>
            <option value="proxy" ${proxy === "proxy" ? "selected" : ""}>仅代理</option>
          </select></label>
        </div>
        <div class="form-subhead">额度与用量 ${quotaMeta ? `<span class="preset-tag ${quotaMeta.tone}" title="${esc(quotaMeta.hint || "")}">${esc(quotaMeta.label)}</span>` : ""}</div>
        <label class="field"><span>用量接口（可选）</span><input id="pf-usage-url" type="url" value="${esc(usageUrl)}" placeholder="留空自动识别（如 OpenCode Go / DeepSeek）"></label>
        <div class="preset-note">${esc(presetNote)}</div>
        <div class="form-subhead">请求适配</div>
        <div class="form-grid">
          <label class="field"><span>max_tokens 参数名</span><input id="pf-max-tokens-param" type="text" value="${esc(maxTokensParam)}"></label>
          <label class="field"><span>reasoning_effort</span><select id="pf-reasoning">
            <option value="true" ${supportsReasoning ? "selected" : ""}>支持</option>
            <option value="false" ${supportsReasoning ? "" : "selected"}>不支持</option>
          </select></label>
          <label class="field"><span>入站含缓存</span><select id="pf-input-cache">
            <option value="true" ${inputIncludesCache ? "selected" : ""}>是</option>
            <option value="false" ${inputIncludesCache ? "" : "selected"}>否</option>
          </select></label>
          <label class="field"><span>额外转发请求头（逗号分隔）</span><input id="pf-forward-headers" type="text" value="${esc(forwardHeaders)}" placeholder="originator"></label>
        </div>
        <div class="field effort-levels-field">
          <span>上游原生思考强度档位</span>
          <div class="effort-levels" id="pf-reasoning-levels" role="group" aria-label="上游原生思考强度档位">
            ${REASONING_EFFORT_OPTIONS.map(([value, label]) => `<label class="effort-level"><input type="checkbox" value="${value}" ${reasoningLevels.includes(value) ? "checked" : ""} ${supportsReasoning ? "" : "disabled"}><span>${esc(label)}</span></label>`).join("")}
          </div>
          <span class="field-hint">留空 = 按预设/名称自动识别档位（${effectiveReasoningLevels.length ? esc(effectiveReasoningLevels.join(" / ")) : "未识别，原样透传"}）；勾选上游实际支持的档位后，请求档位会映射到不低于请求的最近原生档位（超出最高取最高）；客户端档位无法识别时自动回退默认档位。例如 DeepSeek 选 low / high / max，OpenCode Zen 按模型通用档位选择。</span>
        </div>
        <label class="field"><span>默认思考档位（无法匹配时回退）</span><select id="pf-default-reasoning" ${supportsReasoning ? "" : "disabled"}>
          <option value="" ${!defaultReasoning ? "selected" : ""}>自动（high，否则最高档）</option>
          ${REASONING_EFFORT_OPTIONS.map(([value, label]) => `<option value="${value}" ${defaultReasoning === value ? "selected" : ""}>${esc(label)}</option>`).join("")}
        </select></label>
        <label class="field"><span>请求头（每行 Name: value；可用 {session} / {account}）</span><textarea id="pf-headers" rows="2" placeholder="x-opencode-session: {session}">${esc(headersText)}</textarea></label>
        <div class="provider-auto-note">${autoNote}</div>
      </div>
    </details>
  </div>`;
}

function renderProviderDialog() {
  const dialog = $("#provider-dialog");
  const editing = providerUi.editing;
  const picking = !editing && providerUi.step === "pick";
  const preset = !editing && providerUi.presetId && providerUi.presetId !== "custom" ? presetById(providerUi.presetId) : null;
  const cfgProvider = editing ? (state.config?.providers || []).find((p) => p.name === providerUi.name) : null;
  $("#provider-dialog-title").textContent = editing ? "编辑供应商" : "添加供应商";
  $("#provider-dialog-subtitle").textContent = picking
    ? "API 聚合池 · 仅 API Key 账号"
    : editing
      ? providerUi.name || "编辑配置"
      : preset?.name || "自定义配置";
  $("#provider-back").hidden = editing;
  $("#provider-submit").hidden = picking;
  $("#provider-submit").textContent = editing ? "保存" : "添加";
  $("#provider-delete").hidden = !editing;
  const body = $("#provider-form-body");
  body.classList.toggle("provider-panel-body-pick", picking);
  body.classList.toggle("provider-panel-body-form", !picking);
  if (picking) {
    body.innerHTML = renderPresetPicker();
    setTimeout(() => $("#pf-preset-search")?.focus(), 20);
  } else {
    body.innerHTML = providerFormHtml({ editing, cfgProvider, preset });
  }
  dialog.dataset.step = providerUi.step;
}

async function openProviderDialog(name = null) {
  const editing = Boolean(name);
  const cfgProvider = editing ? (state.config?.providers || []).find((p) => p.name === name) : null;
  if (editing && !cfgProvider) return;
  if (!state.presets) {
    try { state.presets = await api("/api/presets"); } catch { state.presets = { presets: [] }; }
  }
  const dialog = $("#provider-dialog");
  dialog.dataset.provider = name || "";
  Object.assign(providerUi, {
    editing,
    name: name || "",
    step: editing ? "form" : "pick",
    presetId: null,
    billingMode: "",
    billingOptions: [],
    category: "all",
    query: "",
    modelOptions: [],
    modelValue: "",
    modelMenuOpen: false,
    modelFetching: false,
  });
  renderProviderDialog();
  if (typeof dialog.showModal === "function") dialog.showModal(); else dialog.setAttribute("open", "");
}

function collectProviderPayload() {
  const name = $("#pf-name").value.trim();
  const wire = $("#pf-wire").value;
  const base_url = $("#pf-base").value.trim();
  const usage_url = $("#pf-usage-url")?.value.trim() || "";
  const auth = $("#pf-auth").value;
  const proxy = $("#pf-proxy").value;
  const billing_mode = $("#pf-billing-mode")?.value || "";
  const max_tokens_param = $("#pf-max-tokens-param")?.value.trim() || "";
  const supports_reasoning_effort = $("#pf-reasoning")?.value !== "false";
  const reasoning_effort_levels = supports_reasoning_effort
    ? $$("#pf-reasoning-levels input[type=checkbox]:checked").map((el) => el.value)
    : [];
  const default_reasoning_effort = supports_reasoning_effort ? ($("#pf-default-reasoning")?.value || "") : "";
  const input_includes_cache = $("#pf-input-cache")?.value !== "false";
  const headers = parseHeaderLines($("#pf-headers")?.value || "");
  const forward_headers = ($("#pf-forward-headers")?.value || "").split(",").map((x) => x.trim()).filter(Boolean);
  const selectedModel = String(providerUi.modelValue || $("#pf-model-value")?.value || "").trim();
  const routes = [];
  if (selectedModel) {
    const info = routeLineInfo(selectedModel);
    if (!info) throw new Error(`路由格式错误：${selectedModel}（应为 模型名 或 别名 = 上游模型）`);
    const item = { alias: info.alias, upstream_model: info.upstream };
    for (const extra of info.extras) {
      const m = extra.match(/^priority\s*=\s*(-?\d+)$/i);
      if (!m) throw new Error(`路由附加项格式错误：${extra}（仅支持 priority=数字）`);
      item.priority = Number(m[1]);
    }
    routes.push(item);
  }
  const accounts = $$(".account-edit", $("#pf-accounts")).map((row, idx) => {
    const val = (f) => $(`[data-field="${f}"]`, row)?.value ?? "";
    const item = {
      name: val("name").trim() || `${providerUi.name || providerUi.presetId || "account"}-${idx + 1}`,
      max_concurrency: Math.min(6, Math.max(1, Number(val("max_concurrency")) || 3)),
      quota_limit: Math.max(0, Number(val("quota_limit")) || 0),
      quota_period_seconds: Number(val("quota_period_seconds")) || 2592000,
    };
    const key = val("api_key").trim();
    if (key) item.api_key = key;
    const env = val("api_key_env").trim();
    if (env) item.api_key_env = env;
    const weightRaw = val("weight").trim();
    if (weightRaw !== "") item.weight = Math.max(0.01, Number(weightRaw) || 1);
    item.proxy = val("proxy");
    const settleRaw = val("quota_settle_seconds").trim();
    if (settleRaw !== "") item.quota_settle_seconds = Math.max(0, Number(settleRaw) || 0);
    const resetRaw = val("quota_reset_at").trim();
    if (resetRaw) item.quota_reset_at = resetRaw;
    const hardRaw = val("hard_floor").trim();
    if (hardRaw !== "") item.quota_hard_floor = Number(hardRaw);
    const multRaw = val("quota_model_multipliers").trim();
    if (multRaw) {
      const mult = {};
      for (const line of multRaw.split(/\r?\n/)) {
        const t = line.trim();
        if (!t) continue;
        const idx = t.indexOf("=");
        if (idx <= 0) throw new Error(`模型倍率格式错误：${t}（应为 模型=倍率）`);
        const v = Number(t.slice(idx + 1).trim());
        if (!Number.isFinite(v) || v <= 0) throw new Error(`模型倍率必须为正数：${t}`);
        mult[t.slice(0, idx).trim()] = v;
      }
      item.quota_model_multipliers = mult;
    }
    const rpm = val("rpm").trim();
    const tpm = val("tpm").trim();
    if (rpm !== "") item.rpm = Number(rpm) || 0;
    if (tpm !== "") item.tpm = Number(tpm) || 0;
    return item;
  });
  const editingProvider = providerUi.editing
    ? (state.config?.providers || []).find((p) => p.name === providerUi.name)
    : null;
  const presetId = providerUi.editing
    ? (editingProvider?.preset || (providerUi.presetId && providerUi.presetId !== "custom" ? providerUi.presetId : ""))
    : (providerUi.presetId && providerUi.presetId !== "custom" ? providerUi.presetId : "");
  return {
    name, wire, base_url, usage_url, auth, proxy, billing_mode, preset: presetId,
    max_tokens_param, supports_reasoning_effort, reasoning_effort_levels, default_reasoning_effort, input_includes_cache,
    headers, forward_headers, accounts, routes, replace_routes: true,
  };
}

// ---------------- agents ----------------

function agentAggList(data = state.agentsData || {}) {
  const aggs = data.aggregations || [];
  if (aggs.length) return aggs;
  return [{ id: "all", name: "全部供应商", models: (state.overview?.routes || []).map((r) => r.alias).filter(Boolean), default_model: data.default_model || state.overview?.default_model }];
}


function agentPoolReady(agent, data = state.agentsData) {
  const agg = (data?.aggregations || []).find((g) => g.id === (agent?.aggregation || "all"));
  const enabled = agg?.enabled_models || [];
  return agent?.id === "claude-desktop" ? enabled.length > 0 : enabled.includes(agent?.model || agg?.default_model);
}
async function checkNewAgentReady(id, model, aggregation) {
  const data = await api("/api/agents");
  state.agentsData = data;
  const agent = (data.agents || []).find((a) => a.id === id);
  if (agent?.enabled || agentPoolReady({ ...agent, id, model, aggregation }, data)) return true;
  toast("当前聚合模型没有已启用账号。请先配置供应商或选择其他聚合模型。");
  return false;
}

function formatTokenCount(n) {
  const v = Number(n) || 0;
  if (v >= 1_000_000 && v % 1_000_000 === 0) return `${v / 1_000_000}M`;
  if (v >= 1000) return `${Number((v / 1000).toFixed(v % 1000 === 0 ? 0 : 1))}K`;
  return String(v);
}

function agentSummaryChips(a, aggs) {
  const savedAgg = a.aggregation || "all";
  const curAgg = aggs.some((g) => g.id === savedAgg) ? savedAgg : "all";
  const agg = aggs.find((g) => g.id === curAgg) || aggs[0];
  const aggName = agg?.name || curAgg;
  const defaultModel = agg?.default_model || state.agentsData?.default_model || "-";
  const modelLabel = a.model || `默认 (${defaultModel})`;
  const modelReady = agentPoolReady(a);
  const fields = Array.isArray(a.config_fields) ? a.config_fields : [];
  const chips = [
    (a.id === "codex" || a.id === "claude-code") ? `<span class="agent-chip"><b>主模型</b><span>官方模型</span></span>` : "",
    `<span class="agent-chip"><b>聚合</b><span>${esc(aggName)}</span></span>`,
    a.id === "claude-desktop"
      ? `<span class="agent-chip"><b>模型</b><span>官方 + 池</span></span>`
      : `<span class="agent-chip"><b>${a.id === "codex" || a.id === "claude-code" ? "子智能体" : "模型"}</b><span>${esc(modelLabel)}</span></span>`,
    !modelReady ? `<span class="agent-chip agent-chip-warn">无已启用账号</span>` : "",
  ];
  if (fields.includes("haiku_model")) {
    const slotText = (value, fallbackOfficial) => {
      if (value === CLAUDE_SLOT_OFFICIAL) return "官方原生（不映射）";
      if (!value || value === CLAUDE_SLOT_DEFAULT) {
        return fallbackOfficial ? "官方原生（不映射）" : `跟随默认（${defaultModel}）`;
      }
      return value;
    };
    const haikuText = a.haiku_model === CLAUDE_SLOT_OFFICIAL
      ? "官方原生（不映射）"
      : (a.haiku_model && a.haiku_model !== CLAUDE_SLOT_DEFAULT ? a.haiku_model : `跟随默认（${defaultModel}）`);
    chips.push(`<span class="agent-chip"><b>Haiku</b><span>${esc(haikuText)}</span></span>`);
    for (const [key, field] of [["Sonnet", "sonnet_model"], ["Opus", "opus_model"], ["Fable", "fable_model"]]) {
      if (!fields.includes(field)) continue;
      const raw = a[field];
      if (!raw) continue;
      const text = slotText(raw, true);
      if (text) chips.push(`<span class="agent-chip"><b>${key}</b><span>${esc(text)}</span></span>`);
    }
  }
  return chips.join("");
}

function renderAgents() {
  const d = state.agentsData || { agents: [], base_url: "", default_model: "", aggregations: [] };
  const aggs = agentAggList(d);
  const cards = (list) => list.map((a) => `<article class="agent-card ${a.enabled ? "enabled" : ""}" data-agent-card="${esc(a.id)}">
      <div class="agent-card-head">
        <div class="agent-left">
          <span class="agent-logo"><img src="/logos/${esc(a.logo || "claude.svg")}" alt="" width="22" height="22"></span>
          <div class="agent-meta">
            <div class="agent-name">
              <h3>${esc(a.name)}</h3>
              <span class="pill neutral">${esc(protocolLabel(a.protocol))}</span>
              ${a.experimental ? `<span class="pill neutral">实验</span>` : ""}
            </div>
            <span class="agent-status" title="${a.enabled ? "连接配置已保存，实际路由待验证" : ""}">${a.enabled ? "已写入配置" : "未接入"}</span>
          </div>
        </div>
        <button class="switch ${a.enabled ? "on" : ""}" type="button" role="switch" aria-checked="${a.enabled ? "true" : "false"}" aria-label="${esc(a.name)} 接入开关" data-action="agent-toggle" data-agent="${esc(a.id)}" data-enabled="${a.enabled ? "true" : "false"}"></button>
      </div>
      <div class="agent-summary">${agentSummaryChips(a, aggs)}</div>
      <div class="agent-card-foot">
        <button class="btn small" type="button" data-action="agent-config" data-agent="${esc(a.id)}">配置</button>
        <span class="spacer"></span>
        ${a.enabled ? `<button class="btn small ghost" type="button" data-action="agent-resync" data-agent="${esc(a.id)}" title="按当前配置重新写入客户端文件（保留首次接入前的原始快照）">重新写入配置</button>` : ""}
      </div>
    </article>`).join("");
  const core = (d.agents || []).filter(a => a.id === "codex" || a.id === "claude-code");
  const others = (d.agents || []).filter(a => a.id !== "codex" && a.id !== "claude-code");
  const warning = aggs.some(a => (a.enabled_models || []).length) ? "" : `<div class="notice warn agent-page-warn"><span>先配置好资源池，再启用新的 Agent。已接入的客户端仍可停用恢复。</span><button class="btn small" type="button" data-action="goto" data-view="providers">配置供应商</button></div>`;
  return `<div id="agents-slot" class="view-slot">${warning}<section class="agent-section"><h2>Tierbend 模式</h2><div class="agent-grid agent-core-grid">${cards(core)}</div></section><section class="agent-section"><h2>通用聚合接入</h2><div class="agent-grid">${cards(others)}</div></section></div>`;
}

function agentConfigHtml(agent, aggs, selectedAgg = null) {
  const savedAgg = selectedAgg || agent.aggregation || "all";
  const curAgg = aggs.some((g) => g.id === savedAgg) ? savedAgg : "all";
  const agg = aggs.find((g) => g.id === curAgg) || aggs[0];
  const models = agg?.models || [];
  const defaultModel = agg?.default_model || state.agentsData?.default_model || "-";
  const enabledModels = agg?.enabled_models || [];
  const availability = (model) => enabledModels.includes(model) ? "" : " · 无已启用账号";
  const fields = Array.isArray(agent.config_fields) ? agent.config_fields : [];
  const modelVal = agent.model || "";
  const contextVal = agent.context_window || 1000000;
  const safeModelVal = models.includes(modelVal) ? modelVal : "";
  const modelOpts = [`<option value="">跟随聚合默认 (${esc(defaultModel)}${availability(defaultModel)})</option>`]
    .concat(models.map((m) => `<option value="${esc(m)}" ${safeModelVal === m ? "selected" : ""}>${esc(m)}${availability(m)}</option>`))
    .join("");
  const claudeSlots = CLAUDE_SLOT_META.filter(([, field]) => fields.includes(field));
  const claudeMapHtml = claudeSlots.length
    ? `<div class="field full claude-map-field">
        <span class="form-subhead">官方原生模型映射</span>
        <div class="claude-map-grid">${claudeSlots.map(([key, field]) => {
          const label = claudeSlotLabel(key);
          const officialLabel = claudeSlotOfficialOption(key);
          const rawVal = agent[field] || "";
          const val = rawVal === CLAUDE_SLOT_DEFAULT || rawVal === CLAUDE_SLOT_OFFICIAL || models.includes(rawVal)
            ? rawVal
            : (field === "haiku_model" ? CLAUDE_SLOT_DEFAULT : CLAUDE_SLOT_OFFICIAL);
          const opts = [
            `<option value="${CLAUDE_SLOT_DEFAULT}" ${val === CLAUDE_SLOT_DEFAULT ? "selected" : ""}>跟随默认模型 (${esc(safeModelVal || defaultModel)})</option>`,
            `<option value="${CLAUDE_SLOT_OFFICIAL}" ${val === CLAUDE_SLOT_OFFICIAL ? "selected" : ""}>${esc(officialLabel)}</option>`,
          ]
            .concat(models.map((m) => `<option value="${esc(m)}" ${val === m ? "selected" : ""}>${esc(m)}</option>`))
            .join("");
          return `<label class="field"><span>${esc(label)}</span><select id="agent-config-${key}" data-claude-slot="${field}">${opts}</select></label>`;
        }).join("")}</div>
        <span class="field-hint">默认仅映射 Haiku 槽位到聚合默认模型，其余槽位保持官方原生模型（不映射）。Claude Code 写入对应环境变量（不映射则不写入），Claude Desktop 使用对应 claude-* 原生家族 ID。</span>
      </div>`
    : "";
  const pathVal = agent.config_path || agent.default_config_path || "";
  const defaultPath = agent.default_config_path || pathVal;
  const multiFileHint = (agent.files || []).length > 1 ? "有多个写入文件时仅覆盖主配置文件，其余文件仍使用默认路径。" : "";
  return `<div class="agent-config-intro">
      <span class="agent-logo"><img src="/logos/${esc(agent.logo || "claude.svg")}" alt="" width="22" height="22"></span>
      <div class="agent-config-copy">
        <div class="agent-name"><h3>${esc(agent.name)}</h3><span class="pill neutral">${esc(protocolLabel(agent.protocol))}</span></div>
        <p>${esc(agent.summary || "")}</p>
      </div>
    </div>
    <div class="form-grid">
      <label class="field full"><span>配置文件路径</span><input id="agent-config-path" type="text" value="${esc(pathVal)}" spellcheck="false" autocomplete="off" placeholder="${esc(defaultPath)}"><span class="field-hint">默认：<span class="mono">${esc(defaultPath)}</span>；支持 ~ 与 {home}/{localappdata}/{appdata} 变量，留空或保持默认路径即可。${multiFileHint}</span></label>
      <label class="field"><span>聚合</span><select id="agent-config-aggregation" aria-label="${esc(agent.name)} 使用的聚合">
        ${aggs.map((g) => `<option value="${esc(g.id)}" ${g.id === curAgg ? "selected" : ""}>${esc(g.name)}${g.builtin ? " · 默认" : ""}</option>`).join("")}
      </select><span class="field-hint">只向该客户端发布所选聚合内的模型。</span></label>
      ${agent.id !== "claude-desktop" ? `<label class="field"><span>${agent.id === "codex" || agent.id === "claude-code" ? "子智能体模型" : "模型"}</span><select id="agent-config-model" aria-label="${esc(agent.name)} 使用的池内模型">
        ${modelOpts}
      </select><span class="field-hint">${agent.id === "codex" ? "留空跟随聚合默认模型；主模型保持 ChatGPT 官方登录，官方请求经本机网关直接转发。" : agent.id === "claude-code" ? "留空跟随聚合默认模型；官方模型保持可见并直达官方，子 Agent 使用这里的池内模型。" : "留空跟随聚合默认模型。"}</span></label>` : ""}
      ${claudeMapHtml}
      ${fields.includes("context_window") ? `<label class="field"><span>上下文上限（tokens）</span><input id="agent-config-context" type="number" min="1024" max="10000000" step="1" inputmode="numeric" value="${esc(contextVal)}"><span class="field-hint">${agent.id === "codex" ? "默认 1,000,000；可手动指定，写入池内模型目录条目。" : "默认 1,000,000；可手动指定，输出上限固定 1M 无需配置。"}</span></label>` : ""}
    </div>
    ${agent.id === "codex" ? `<div class="notice subtle">Codex 整体经本机网关代理：主模型保留 ChatGPT 官方登录，官方模型请求直接转发到 ChatGPT 后端（不进入池子调度/统计）；池内模型进入池子调度，子智能体默认使用这里选择的池内模型。</div>` : ""}
    ${agent.id === "claude-code" ? `<div class="notice subtle">Claude Code 经本机网关代理：内置官方模型保持可见并直达 Anthropic（仅在本机回环监听下，临时只读本机 Claude 登录凭据，不保存、不刷新）；聚合池模型以 tb-claude-&lt;别名&gt;[1m] 追加进 /model 并走池子调度；子 Agent 默认使用这里选择的池内模型。</div>` : ""}
    ${agent.id === "claude-desktop" ? `<div class="notice subtle">Claude Desktop 经本机网关代理（需完全重启生效）：模型列表保留官方模型并追加聚合池模型 claude-fable-tb-*，官方模型直达 Anthropic，池模型走聚合调度；子 Agent 跟随主模型，不支持单独绑定。</div>` : ""}
    ${agent.id === "antigravity" ? `<div class="notice subtle">上下文上限写入 Antigravity 模型表；输出上限固定 1,000,000 tokens。</div>` : ""}`;
}

function openAgentConfigDialog(id) {
  const agent = (state.agentsData?.agents || []).find((a) => a.id === id);
  if (!agent) return;
  const aggs = agentAggList(state.agentsData || {});
  state.agentConfig = { id };
  $("#agent-config-title").textContent = `配置 ${agent.name}`;
  $("#agent-config-body").innerHTML = agentConfigHtml(agent, aggs);
  const dialog = $("#agent-config-dialog");
  if (typeof dialog.showModal === "function") dialog.showModal(); else dialog.setAttribute("open", "");
}

function refreshAgentConfigModels(aggId) {
  const agent = (state.agentsData?.agents || []).find((a) => a.id === state.agentConfig?.id);
  if (!agent) return;
  const aggs = agentAggList(state.agentsData || {});
  const pathVal = $("#agent-config-path")?.value;
  const contextVal = $("#agent-config-context")?.value;
  const html = agentConfigHtml(agent, aggs, aggId);
  $("#agent-config-body").innerHTML = html;
  if (pathVal != null) { const el = $("#agent-config-path"); if (el) el.value = pathVal; }
  if (contextVal != null) { const el = $("#agent-config-context"); if (el) el.value = contextVal; }
}

// ---------------- aggregations ----------------

function renderAggregations() {
  const data = state.aggregations || { aggregations: [], providers: [] };
  const list = data.aggregations || [];
  const cards = list.map((a) => {
    const providers = a.providers || [];
    const models = a.models || [];
    const isAll = Boolean(a.builtin);
    const accountCount = Number.isFinite(Number(a.account_count)) ? Number(a.account_count) : null;
    const defaultModel = a.default_model || models[0] || "";
    const otherModels = models.filter((m) => m !== defaultModel);
    const pencilIcon = `<svg viewBox="0 0 24 24" aria-hidden="true"><path d="m4 20 4.2-1 10.4-10.4a2.1 2.1 0 0 0-3-3L5.2 16 4 20Z"/><path d="m13.8 6.4 3.8 3.8"/></svg>`;
    return `<section class="panel aggregation-card ${isAll ? "builtin" : ""}">
      <div class="aggregation-head">
        <div class="aggregation-title">
          <span class="aggregation-mark" aria-hidden="true">${isAll ? "★" : "◎"}</span>
          <h2>${esc(a.name)}</h2>
          ${isAll ? `<span class="pill accent">默认</span>` : `<span class="pill neutral">自定义</span>`}
        </div>
        ${isAll ? "" : `<div class="aggregation-actions">
          <button class="btn small ghost" type="button" data-action="edit-aggregation" data-id="${esc(a.id)}">编辑</button>
          <button class="btn small ghost bad-text" type="button" data-action="delete-aggregation" data-id="${esc(a.id)}">删除</button>
        </div>`}
      </div>
      <div class="aggregation-desc">${isAll
        ? "自动包含当前所有已配置供应商；新增供应商或模型路由会立即出现在这个聚合里。"
        : `只发布所选供应商的模型路由；独立入口 <code>/agg/${esc(a.id)}/v1</code>。`}</div>
      <div class="aggregation-lines">
        <div class="aggregation-line"><span class="agg-k">供应商 / 账号</span><div class="agg-chips">${providers.map((n) => {
          const picked = a.accounts && Array.isArray(a.accounts[n]) ? a.accounts[n] : null;
          return `<span class="chip">${esc(n)}${picked ? ` · ${esc(picked.join(" / "))}` : ""}</span>`;
        }).join("") || `<span class="agg-muted">暂无供应商</span>`}</div></div>
        <div class="aggregation-line"><span class="agg-k">默认聚合模型</span><div class="agg-default-model" data-agg-default="${esc(a.id)}" data-model-name="${esc(defaultModel)}">
          <span class="agg-default-name mono">${defaultModel ? esc(defaultModel) : "暂无可用路由"}${defaultModel && !(a.enabled_models || []).includes(defaultModel) ? " · 无已启用账号" : ""}</span>
          ${defaultModel ? `<button class="icon-btn pencil-btn" type="button" data-action="rename-default-model" data-id="${esc(a.id)}" aria-label="修改默认聚合模型名称" title="修改默认聚合模型名称">${pencilIcon}</button>` : ""}
        </div></div>
        ${otherModels.length ? `<div class="aggregation-line"><span class="agg-k">其他模型</span><div class="agg-chips">${otherModels.map((m) => `<span class="chip mono">${esc(m)}${(a.enabled_models || []).includes(m) ? "" : " · 无已启用账号"}</span>`).join("")}</div></div>` : ""}
      </div>
      <div class="aggregation-foot">
        <span class="section-meta">${providers.length} 个供应商 · ${accountCount == null ? "-" : accountCount} 个账号 · ${models.length} 个模型 · ${Number(a.enabled_account_count)||0} 个已启用路由账号</span>
        <span class="section-meta">${isAll ? "入口 <code>/v1</code>" : `入口 <code>/agg/${esc(a.id)}/v1</code>`}</span>
      </div>
    </section>`;
  }).join("");
  return `<div id="aggregations-slot" class="view-slot">
    <div class="page-head-row">
      <span class="section-meta">聚合决定每个 Agent 可见的模型与可调度的供应商；默认聚合包含全部供应商</span>
      <button class="btn primary" type="button" data-action="add-aggregation">新建聚合</button>
    </div>
    <div class="aggregation-list">${cards || `<section class="panel"><div class="empty">暂无聚合</div></section>`}</div>
    <div class="notice">在 Agent 页面可为每个客户端选择使用的聚合。修改或新建聚合后，已接入的客户端需要点击「重新写入配置」才会更新模型列表。</div>
  </div>`;
}

function startAggregationRename(id) {
  const box = document.querySelector(`[data-agg-default="${CSS.escape(id)}"]`);
  if (!box || box.querySelector(".agg-default-input")) return;
  const agg = (state.aggregations?.aggregations || []).find((a) => a.id === id);
  const current = agg?.default_model || box.dataset.modelName || "";
  box.innerHTML = `<input class="agg-default-input mono" type="text" value="${esc(current)}" maxlength="64" spellcheck="false" autocomplete="off" aria-label="默认聚合模型名称">
    <button class="btn small primary" type="button" data-agg-rename-save>保存</button>
    <button class="btn small ghost" type="button" data-agg-rename-cancel>取消</button>`;
  const input = box.querySelector("input");
  input.focus();
  input.select();
  const saveBtn = box.querySelector("[data-agg-rename-save]");
  const cancel = async () => {
    state.aggregations = null;
    await refreshViewData();
  };
  const save = async () => {
    const name = input.value.trim();
    if (!name) { toast("默认聚合模型名称不能为空"); input.focus(); return; }
    if (/\s/.test(name)) { toast("默认聚合模型名称不能包含空白字符"); input.focus(); return; }
    if (saveBtn) saveBtn.disabled = true;
    try {
      await api(`/api/aggregations/${encodeURIComponent(id)}/default-model-name`, {
        method: "PUT",
        body: JSON.stringify({ name }),
      });
      toast("已更新默认聚合模型名称");
      state.aggregations = null;
      await refreshViewData();
    } catch (err) {
      toast(`修改失败：${err.message}`);
      if (saveBtn) saveBtn.disabled = false;
    }
  };
  input.addEventListener("keydown", (event) => {
    if (event.key === "Enter") { event.preventDefault(); save(); }
    else if (event.key === "Escape") { event.preventDefault(); cancel(); }
  });
  saveBtn?.addEventListener("click", save);
  box.querySelector("[data-agg-rename-cancel]")?.addEventListener("click", cancel);
}

function openAggregationDialog(id = null) {
  const data = state.aggregations || { aggregations: [], providers: [] };
  const all = data.aggregations || [];
  const agg = id ? all.find((a) => a.id === id) : null;
  if (id && (!agg || agg.builtin)) return;
  $("#aggregation-dialog-title").textContent = agg ? "编辑聚合" : "新建聚合";
  $("#agg-id").value = agg ? agg.id : "";
  $("#agg-name").value = agg ? agg.name : "";
  const selected = new Set(agg ? (agg.providers || []) : []);
  const providers = data.providers || [];
  $("#agg-providers").innerHTML = providers.length
    ? providers.map((p) => {
      const pname = p.name;
      const accounts = Array.isArray(p.accounts) ? p.accounts : [];
      const checkedProvider = selected.has(pname);
      const savedAccounts = agg?.accounts && Array.isArray(agg.accounts[pname]) ? new Set(agg.accounts[pname]) : null;
      const accountChecks = accounts.map((acc) => {
        const checked = checkedProvider && (!savedAccounts || savedAccounts.has(acc));
        return `<label class="agg-account-option">
          <input type="checkbox" data-agg-account="${esc(pname)}" value="${esc(acc)}" ${checked ? "checked" : ""} ${checkedProvider ? "" : "disabled"}>
          <span>${esc(acc)}</span>
        </label>`;
      }).join("");
      return `<div class="agg-provider-option" data-provider="${esc(pname)}">
        <label class="agg-provider-head">
          <input type="checkbox" class="agg-provider-check" value="${esc(pname)}" ${checkedProvider ? "checked" : ""}>
          <span class="agg-provider-name">${esc(pname)}</span>
          <span class="pill neutral">${esc(p.wire)}</span>
          <span class="agg-provider-meta">${esc(p.account_count)} 个账号</span>
        </label>
        <div class="agg-account-list">${accountChecks || `<span class="agg-muted">暂无账号</span>`}</div>
      </div>`;
    }).join("")
    : `<div class="empty">还没有已配置的供应商，请先到「供应商」页面添加。</div>`;
  $("#agg-delete").hidden = !agg;
  const dialog = $("#aggregation-dialog");
  if (typeof dialog.showModal === "function") dialog.showModal(); else dialog.setAttribute("open", "");
}

function agentActionLabel(action) {
  return ({ create: "新建", modify: "修改", noop: "无变化", restore: "恢复原文件", delete: "删除注入文件" })[action] || action;
}

function openAgentDialog(id, action, preview, model = "", aggregation = "all") {
  const agent = (state.agentsData?.agents || []).find((a) => a.id === id);
  const name = agent?.name || id;
  const alreadyEnabled = action === "enable" && Boolean(agent?.enabled);
  state.agentPending = { id, action, force: false, model, aggregation, resync: alreadyEnabled };
  $("#agent-dialog-title").textContent = `${action === "enable" ? (alreadyEnabled ? "更新" : "接入") : "停用"} ${name}`;
  $("#agent-confirm-btn").textContent = action === "enable" ? "确认写入" : "确认恢复";
  $("#agent-confirm-btn").disabled = false;
  const files = preview?.files || [];
  const conflicts = preview?.conflicts || [];
  const filesHtml = files.map((f) => {
    const diffBlock = f.diff ? `<pre class="diff">${esc(f.diff)}</pre>` : "";
    const counts = f.added_lines != null || f.removed_lines != null
      ? `<span class="diff-count">+${f.added_lines || 0} −${f.removed_lines || 0}</span>` : "";
    const conflictTag = f.modified_since_inject ? `<span class="pill warn">接入后被修改</span>` : "";
    return `<details class="agent-file"><summary class="agent-file-head"><span class="pill neutral">${esc(agentActionLabel(f.action))}</span><span class="mono agent-file-path">${esc(f.path)}</span>${counts}${conflictTag}</summary>
      ${diffBlock}
    </details>`;
  }).join("");

  const modelLabel = preview?.default_model || "—";
  const dual = agent?.id === "codex" || agent?.id === "claude-code";
  const official = dual || agent?.id === "claude-desktop";
  const aggs = agentAggList(state.agentsData || {});
  const agg = aggs.find((g) => g.id === (preview?.aggregation || aggregation));
  const aggLabel = agg?.name || preview?.aggregation || aggregation;
  const fields = Array.isArray(agent?.config_fields) ? agent.config_fields : [];
  const mapParts = ["haiku_model","sonnet_model","opus_model","fable_model"].filter(k => fields.includes(k) && preview?.[k]).map(k => `${k.replace("_model","")}=${preview[k]}`);
  const item = (label, value) => `<div class="agent-review-item"><span>${label}</span><strong>${value}</strong></div>`;
  const context = preview?.context_window ? item("上下文上限", esc(String(preview.context_window))) : "";
  const routeNote = ({
    codex: "主模型保留 ChatGPT 官方登录；官方请求直通，不占用池内账号。",
    "claude-code": "官方模型直通 Anthropic（仅本机回环监听，临时只读原登录凭据）；子 Agent 使用池模型。",
    "claude-desktop": "官方模型直通 Anthropic（仅本机回环监听）；子 Agent 跟随主模型，完全重启 Claude Desktop 后生效。"
  })[agent?.id] || "此客户端将通过 Tierbend 聚合池发送模型请求。";
  const intro = action === "enable"
    ? `<section class="agent-review"><p class="agent-review-note">${routeNote}</p>
      <div class="agent-review-grid">
        ${official ? item("主模型", agent.id==="claude-desktop" ? "官方或聚合（子 Agent 跟随主模型）" : "官方模型（保持原登录）") : ""}
        ${item(dual ? "子模型" : "聚合模型", `<code>${esc(modelLabel)}</code>`)}
        ${item("聚合", esc(aggLabel))}
        ${item("API 地址", `<code>${esc(preview?.v1_url || preview?.root_url || "")}</code>`)}
        ${context}
        ${item("客户端密钥（已脱敏）", `<code>${esc(preview?.api_key_masked || "—")}</code>`)}
        ${mapParts.length ? item("模型映射", mapParts.map(p=>`<code>${esc(p)}</code>`).join(" / ")) : ""}
      </div><p class="agent-review-foot"><span>修改前保留原始文件快照，停用时可恢复。</span> <span>${preview?.model_selection ? "已指定聚合模型。" : "使用聚合默认模型。"}</span></p>${agentPoolReady({ ...agent, model: preview?.model_selection || "", aggregation: preview?.aggregation || aggregation }) ? "" : `<p class="agent-review-note">当前聚合模型没有已启用账号。请先配置供应商或选择其他聚合模型。</p>`}</section>`
    : `<div class="notice">将根据接入前的快照恢复客户端文件。</div>`;


  const conflictWarn = conflicts.length
    ? `<div class="notice warn">以下文件在接入后被修改过：${esc(conflicts.join("、"))}。默认不会覆盖；确认可覆盖时可强制恢复。</div>` : "";
  $("#agent-dialog-body").innerHTML = `${intro}${conflictWarn}<div class="agent-files">${filesHtml || `<div class="empty">没有需要变更的文件</div>`}</div>`;
  const dialog = $("#agent-dialog");
  if (typeof dialog.showModal === "function") dialog.showModal(); else dialog.setAttribute("open", "");
}

// ---------------- settings ----------------

function pricingEditorHtml(cfg) {
  const pm = cfg.pricing_models || {};
  const pd = cfg.pricing_default || {};
  const aliases = (cfg.routes || []).map((r) => r.alias).filter(Boolean);
  const modelNames = Array.from(new Set([...aliases, ...Object.keys(pm)]));
  const rateFields = ["input_per_million", "output_per_million", "cache_read_per_million", "cache_create_per_million"];
  const ratesHtml = (r) => rateFields.map((k) => `<input data-price-field="${k}" type="number" min="0" step="any" value="${Number(r?.[k] ?? pd?.[k] ?? 0)}" aria-label="${k}">`).join("");
  return `<section class="panel wide">
    <div class="card-head"><h2>本地计价（估算口径）</h2><span class="pill neutral">每百万 token</span></div>
    <form id="pricing-form" class="form-body">
      <div class="form-grid pricing-meta">
        <label class="field"><span>币种</span><input id="price-currency" type="text" value="${esc(cfg.pricing_currency || "USD")}"></label>
        <label class="field"><span>符号</span><input id="price-symbol" type="text" value="${esc(cfg.pricing_currency_symbol || "$")}"></label>
        <label class="field"><span>额度单位</span><input id="price-unit" type="text" value="${esc(cfg.price_unit || "额度点")}"></label>
      </div>
      <div class="price-table">
        <div class="price-row price-head"><span>模型</span><span>输入</span><span>输出</span><span>缓存读</span><span>缓存写</span></div>
        <div class="price-row" data-price-model="__default__"><span class="mono">默认</span>${ratesHtml(pd)}</div>
        ${modelNames.map((n) => `<div class="price-row" data-price-model="${esc(n)}"><span class="mono">${esc(n)}</span>${ratesHtml(pm[n] || pd)}</div>`).join("")}
      </div>
      <div class="form-actions"><button class="btn primary" type="submit">保存计价</button></div>
    </form>
  </section>`;
}

function renderSettings() {
  const cfg = state.config || {};
  const effectiveLang = cfg.effective_language || (cfg.server && cfg.server.language) || "zh";
  const net = state.network?.settings || cfg.network || {};
  const retention = Number(cfg.server?.log_retention_days);
  const strategy = cfg.pool?.strategy || "tiered";
  const strategyLabel = strategy === "tiered" ? "三层百分比（月 → 周 → 5 小时 · 6% 同步池）" : strategy;
  const host = cfg.server?.host === "0.0.0.0" ? "127.0.0.1" : (cfg.server?.host || "127.0.0.1");
  const routes = (cfg.routes || []).map((r) => r.alias).filter(Boolean);
  const currentDefault = cfg.server?.default_model || state.overview?.default_model || routes[0] || "";
  const ps = state.network?.settings || cfg.network || {};
  const proxy = state.network?.proxy || {};
  const proxyState = proxy.state || "unknown";
  const proxyStateLabel = ({ disabled: "已关闭", unknown: "未检测", checking: "检测中", up: "可用", down: "不可用" })[proxyState] || proxyState;
  const proxyPillCls = proxyState === "up" ? "good" : proxyState === "down" ? "bad" : proxyState === "checking" ? "warn" : "neutral";
  const proxyActive = proxy.active_url || "";
  const proxyReason = proxy.reason || "";
  const proxyChecked = proxy.checked_at ? new Date(proxy.checked_at * 1000).toLocaleTimeString() : "-";
  const probeUrl = ps.probe_url || "";
  const probeDebounce = ps.failure_probe_debounce_seconds ?? 5;
  const providerRoutes = state.network?.providers || [];
  const proxyMode = ps.mode || "auto";
  const proxyUrl = ps.url || "";
  const candidates = (ps.candidates || []).join("\n");
  const ports = (ps.ports || []).join(", ");
  const quotaPolicy = cfg.pool?.quota || {};
  const hardPct = Number.isFinite(Number(quotaPolicy.hard_floor)) ? Number((Number(quotaPolicy.hard_floor) * 100).toFixed(2)) : "";
  return `<div id="settings-slot" class="settings-grid settings-slim">
    <section class="panel">
      <div class="card-head"><h2>接口配置</h2><span class="pill neutral">本机 API</span></div>
      <form id="server-form" class="form-body">
        <div class="form-grid">
          <label class="field"><span>监听地址</span><input id="set-host" type="text" value="${esc(cfg.server?.host || "127.0.0.1")}" placeholder="127.0.0.1" required></label>
          <label class="field"><span>端口</span><input id="set-port" type="number" min="1" max="65535" step="1" value="${esc(cfg.server?.port || 15722)}" required></label>
          <label class="field full"><span>客户端 API Key</span><input id="set-client-key" type="text" autocomplete="off" spellcheck="false" value="${esc(cfg.server?.client_key || "")}" placeholder="sk-local-..." required></label>
          <label class="field full"><span>默认模型</span><select id="set-default-model">
            ${routes.map((m) => `<option value="${esc(m)}" ${m === currentDefault ? "selected" : ""}>${esc(m)}</option>`).join("") || `<option value="">暂无路由模型</option>`}
          </select></label>
        </div>
        <div class="form-actions">
          <span class="section-meta">监听地址 / 端口保存后需重启 Tierbend 生效；客户端 Key 与默认模型立即生效。</span>
          <button class="btn primary" type="submit">保存接口配置</button>
        </div>
      </form>
    </section>
    <section class="panel">
      <div class="card-head"><h2>本地代理</h2><span class="pill ${proxyPillCls}">代理${esc(t(proxyStateLabel))}</span></div>
      <div class="info-list" style="margin-bottom:10px">
        <div class="info-row"><span class="k">全局状态</span><span class="v">${esc(t(proxyStateLabel))}${proxyActive ? ` · <span class="mono">${esc(proxyActive)}</span>` : ""}</span></div>
        <div class="info-row"><span class="k">最近检测</span><span class="v">${esc(proxyChecked)}${proxyReason ? ` · ${esc(t(proxyReason))}` : ""}</span></div>
      </div>
      <form id="network-form" class="form-body">
        <div class="form-grid">
          <label class="field"><span>模式</span><select id="set-proxy-mode">
            <option value="auto" ${proxyMode === "auto" ? "selected" : ""}>自动（直连优先）</option>
            <option value="manual" ${proxyMode === "manual" ? "selected" : ""}>手动</option>
            <option value="off" ${proxyMode === "off" ? "selected" : ""}>关闭</option>
          </select></label>
          <label class="field"><span>本地代理地址</span><input id="set-proxy-url" type="text" value="${esc(proxyUrl)}" placeholder="http://127.0.0.1:7890"></label>
          <label class="field full"><span>候选代理（每行一个）</span><textarea id="set-proxy-candidates" rows="2" placeholder="http://127.0.0.1:7890">${esc(candidates)}</textarea></label>
          <label class="field"><span>探测端口（逗号分隔）</span><input id="set-proxy-ports" type="text" value="${esc(ports)}"></label>
          <label class="field full"><span>探测地址（经代理验证真实流量，留空用默认）</span><input id="set-proxy-probe-url" type="url" value="${esc(probeUrl)}" placeholder="https://www.gstatic.com/generate_204"></label>
          <label class="field"><span>失败探测去抖（秒）</span><input id="set-proxy-debounce" type="number" min="0" value="${esc(probeDebounce)}" aria-label="失败探测去抖秒数" title="代理不可用且直连也失败时，失败触发的自动探测最小间隔；0 表示不去抖，手动检测不受限"></label>
          <label class="field"><span>探测超时（秒）</span><input id="set-proxy-timeout" type="number" min="0.1" step="0.1" value="${esc(ps.probe_timeout_seconds ?? 2.5)}" aria-label="探测超时秒数" title="单次网络探测超时"></label>
        </div>
        <div class="form-actions">
          <span class="section-meta">启动时检测一次；可用后不再定时探测，仅请求失败时确认状态。Codex 官方转发优先代理；供应商可各自设置直连/优先代理/自动。</span>
          <button class="btn" type="button" data-action="network-probe">立即检测</button>
          <button class="btn primary" type="submit">保存本地代理</button>
        </div>
      </form>
      ${providerRoutes.length ? `<div class="info-list" style="margin-top:10px">${providerRoutes.map((p) => `<div class="info-row"><span class="k">${esc(p.name)}</span><span class="v">${esc(proxyModeLabel(p.policy))}${p.learned_path ? ` · ${esc(tf("已验证 {0}", p.learned_path))}` : ` · ${esc(t("未学习"))}`}</span></div>`).join("")}</div>` : ""}
    </section>
    <section class="panel">
      <div class="card-head"><h2>额度阈值</h2><span class="pill neutral">池级默认</span></div>
      <form id="quota-policy-form" class="form-body">
        <div class="form-grid">
          <label class="field"><span>硬阈值（剩余 %）</span><input id="set-hard-threshold" type="number" min="0" max="100" step="0.1" value="${esc(hardPct)}" placeholder="2" title="剩余额度比例低于该值时停止调度该账号"></label>
        </div>
        <div class="form-actions">
          <span class="section-meta">剩余百分比低于硬阈值时停止调度该账号；账号可在供应商的额度设置里单独覆盖。保存后立即生效。</span>
          <button class="btn primary" type="submit">保存额度阈值</button>
        </div>
      </form>
    </section>
    <section class="panel">
      <div class="card-head"><h2>语言</h2><span class="pill neutral">${esc(cfg.effective_language || effectiveLang || "zh").toUpperCase()}</span></div>
      <form id="language-form" class="form-body">
        <div class="form-grid">
          <label class="field full"><span>界面语言</span><select id="set-language">
            <option value="auto" ${(cfg.language || "auto") === "auto" ? "selected" : ""}>自动（跟随系统）</option>
            <option value="zh" ${cfg.language === "zh" ? "selected" : ""}>简体中文</option>
            <option value="en" ${cfg.language === "en" ? "selected" : ""}>English</option>
          </select></label>
        </div>
        <div class="form-actions">
          <span class="section-meta">跟随系统语言；匹配不到时默认英语。</span>
          <button class="btn primary" type="submit">保存</button>
        </div>
      </form>
    </section>
    <section class="panel">
      <div class="card-head"><h2>运行信息</h2><span class="pill neutral">v${esc(state.overview?.version || "")}</span></div>
      <div class="info-list">
        <div class="info-row"><span class="k">监听</span><span class="v">${esc(cfg.server?.host || "")}:${esc(cfg.server?.port || "")}</span></div>
        <div class="info-row"><span class="k">API 入口</span><span class="v">http://${esc(host)}:${esc(cfg.server?.port || "")}/v1</span></div>
        <div class="info-row"><span class="k">默认模型</span><span class="v">${esc(currentDefault || "-")}</span></div>
        <div class="info-row"><span class="k">客户端密钥${cfg.server?.client_key_auto ? "（自动生成）" : ""}</span><span class="v mono">${esc(cfg.server?.client_key || "未配置")}</span>${cfg.server?.client_key ? `<button class="btn small ghost" type="button" data-copy="${esc(cfg.server.client_key)}">复制</button>` : ""}</div>
        <div class="info-row"><span class="k">调度</span><span class="v">${esc(strategyLabel)}</span></div>
        <div class="info-row"><span class="k">同步</span><span class="v">${t(cfg.pool?.quota?.sync === "equal" ? "进度对齐" : "周期节奏")} · ${t(cfg.pool?.quota?.free_first ? "免费优先" : "按路由")}</span></div>
        <div class="info-row"><span class="k">配置</span><span class="v mono">${esc(cfg.path || "")}</span></div>
        <div class="info-row"><span class="k">日志留存</span><span class="v">${retention > 0 ? `${esc(retention)} 天` : "永久保留"}</span></div>
      </div>
    </section>
  </div>`;
}

// ---------------- routing / loading ----------------

function currentView() {
  const hash = location.hash.replace(/^#/, "");
  if (LEGACY_VIEWS[hash]) return LEGACY_VIEWS[hash];
  return Object.prototype.hasOwnProperty.call(VIEWS, hash) ? hash : "overview";
}

function updateChrome(view) {
  const title = VIEWS[view] || VIEWS.overview;
  document.title = `${t(title)} · Tierbend`;
  $("#page-title").textContent = title;
  $$("[data-view]").forEach((el) => el.classList.toggle("active", el.dataset.view === view));
}

function setOnline(ok) {
  $("#side-dot").className = "status-dot " + (ok ? "online" : "bad");
  $("#side-state").textContent = ok ? "网关在线" : "网关离线";
  const sub = $("#side-pool-state");
  if (sub) sub.textContent = !ok ? "连接失败" : !state.overview ? "资源池状态未知" : activeAccounts().length === 0 ? "资源池无已启用账号" : activeAccounts().every(a => a.state === "cooldown") ? "已启用账号均在冷却" : "资源池有已启用账号";
}

function usageQueryParams() {
  const params = new URLSearchParams({ range: state.usageRange });
  for (const k of ["provider", "model", "app"]) {
    if (state.filters[k]) params.set(k, state.filters[k]);
  }
  return params;
}

async function loadUsageData() {
  const params = usageQueryParams();
  const reqParams = new URLSearchParams(params);
  reqParams.set("limit", "120");
  if (state.filters.ok) reqParams.set("ok", state.filters.ok);
  const [usage, requests] = await Promise.all([
    api(`/api/usage?${params.toString()}`),
    api(`/api/requests?${reqParams.toString()}`),
  ]);
  // 供应商 / 应用 / 模型联动：当前筛选值已不在服务端返回的可选集合中时清空并重取一次
  const f = usage.filters || {};
  let changed = false;
  if (state.filters.provider && !(f.providers || []).includes(state.filters.provider)) {
    state.filters.provider = "";
    changed = true;
  }
  if (state.filters.model && !(f.models || []).includes(state.filters.model)) {
    state.filters.model = "";
    changed = true;
  }
  if (state.filters.app && !(f.apps || []).includes(state.filters.app)) {
    state.filters.app = "";
    changed = true;
  }
  if (changed) return loadUsageData();
  state.usage = usage;
  state.requests = requests;
  state.syncedAt = new Date();
  setOnline(true);
  if (state.selectedAccount && !accountOrder().includes(state.selectedAccount)) state.selectedAccount = null;
}

async function loadOverviewData() {
  const [overview, agentsData] = await Promise.all([api("/api/overview"), api("/api/agents")]);
  state.overview = overview;
  state.agentsData = agentsData;
  await loadUsageData();
}

async function loadQuotaHistory(win = state.poolWindow, axis = state.poolAxis) {
  const key = `${win}:${axis}`;
  try {
    const data = await api(`/api/quota/history?window=${encodeURIComponent(win)}&axis=${encodeURIComponent(axis)}`);
    state.quotaHistory[key] = data;
  } catch (err) {
    state.quotaHistory[key] = { error: err.message, points: [], window: win, axis };
  }
  return state.quotaHistory[key];
}

async function ensureQuotaView() {
  await loadQuotaHistory(state.poolWindow, state.poolAxis);
  if (currentView() === "overview") {
    const slot = document.getElementById("quota-slot");
    if (slot && !slot.hidden) slot.innerHTML = renderQuota();
  }
}

async function refreshOfficialQuota(force = false) {
  try {
    state.officialQuota = await api(`/api/official-quota${force ? "?refresh=1" : ""}`);
  } catch (err) {
    state.officialQuota = { error: err.message, items: [] };
  }
  if (currentView() === "overview") {
    const slot = document.getElementById("quota-slot");
    if (slot && !slot.hidden) slot.innerHTML = renderQuota();
  }
}

async function refreshQuota(force = false) {
  const officialLoad = refreshOfficialQuota(force);
  try {
    const quota = await api(`/api/quota${force ? "?refresh=1" : ""}`);
    state.quota = quota;
    await loadQuotaHistory(state.poolWindow, state.poolAxis);
    const tip = $("#quota-tip");
    if (tip) { tip.hidden = true; tip.dataset.account = ""; }
    if (currentView() === "overview") {
      const slot = document.getElementById("quota-slot");
      if (slot && !slot.hidden) slot.innerHTML = renderQuota();
    }
  } catch (err) {
    const slot = document.getElementById("quota-slot");
    if (slot) slot.innerHTML = `<section class="panel quota-panel"><div class="section-head"><div class="section-title">${quotaTitleHtml()}</div></div>${renderOfficialSection()}<div class="empty">额度读取失败：${esc(err.message)}</div></section>`;
  }
  void officialLoad;
}

function setRefreshing(on) {
  state.refreshing = Boolean(on);
  const btn = $("#refresh-btn");
  if (!btn) return;
  btn.classList.toggle("spinning", state.refreshing);
  btn.setAttribute("aria-busy", state.refreshing ? "true" : "false");
}

let refreshPromise = null;
async function refreshViewData({ manual = false, forceQuota = false } = {}) {
  if (refreshPromise) return refreshPromise;
  const view = currentView();
  state.view = view;
  setRefreshing(true);
  refreshPromise = (async () => {
    try {
      if (view === "overview") {
        const force = manual || forceQuota || state.forceQuotaRefresh === true;
        state.forceQuotaRefresh = false;
        await Promise.all([
          (async () => {
            await loadOverviewData();
          })(),
          refreshQuota(force),
        ]);
        if (currentView() === "overview") patchOverviewSlots();
      } else if (view === "providers") {
        const [cfg, overview] = await Promise.all([api("/api/config"), api("/api/overview")]);
        state.config = cfg;
        state.overview = overview;
        setOnline(true);
        const slot = document.getElementById("providers-slot");
        if (slot) slot.outerHTML = renderProviders();
      } else if (view === "aggregations") {
        const [data, overview] = await Promise.all([api("/api/aggregations"), api("/api/overview")]);
        state.aggregations = data;
        state.overview = overview;
        setOnline(true);
        const slot = document.getElementById("aggregations-slot");
        if (slot) slot.outerHTML = renderAggregations();
      } else if (view === "agents") {
        const [data, overview] = await Promise.all([api("/api/agents"), api("/api/overview")]);
        state.agentsData = data;
        state.overview = overview;
        setOnline(true);
        const slot = document.getElementById("agents-slot");
        if (slot) slot.outerHTML = renderAgents();
      } else if (view === "settings") {
        const [cfg, net, overview] = await Promise.all([api("/api/config"), api("/api/network"), api("/api/overview")]);
        state.config = cfg;
        state.network = net;
        state.overview = overview;
        setOnline(true);
        const slot = document.getElementById("settings-slot");
        if (slot) slot.outerHTML = renderSettings();
      }
      state.lastRefreshAt = Date.now();
      if (manual) toast("已刷新");
    } catch (err) {
      setOnline(false);
      toast(`刷新失败：${err?.message || err}`);
    } finally {
      setRefreshing(false);
      refreshPromise = null;
      scheduleAutoRefresh();
    }
  })();
  return refreshPromise;
}

async function reloadUsage() {
  try {
    await loadUsageData();
    rerenderFromCache();
  } catch (err) {
    toast(`加载失败：${err.message}`);
  }
}

async function fetchView(view) {
  if (view === "overview") {
    await loadOverviewData();
    return renderOverview();
  }
  if (view === "providers") {
    const [cfg, overview] = await Promise.all([api("/api/config"), api("/api/overview")]);
    state.config = cfg;
    state.overview = overview;
    setOnline(true);
    return renderProviders();
  }
  if (view === "aggregations") {
    const [data, overview] = await Promise.all([api("/api/aggregations"), api("/api/overview")]);
    state.aggregations = data;
    state.overview = overview;
    setOnline(true);
    return renderAggregations();
  }
  if (view === "agents") {
    const [data, overview] = await Promise.all([api("/api/agents"), api("/api/overview")]);
    state.agentsData = data;
    state.overview = overview;
    setOnline(true);
    return renderAgents();
  }
  if (view === "settings") {
    const [cfg, net, overview] = await Promise.all([api("/api/config"), api("/api/network"), api("/api/overview")]);
    state.config = cfg;
    state.network = net;
    state.overview = overview;
    setOnline(true);
    return renderSettings();
  }
  return "";
}

function usageSkeletonHtml() {
  const grid = [0, 0.5, 1].map((f) => {
    const y = 14 + 208 - f * 208;
    return `<line class="chart-grid" x1="58" y1="${y.toFixed(1)}" x2="948" y2="${y.toFixed(1)}"/>`;
  }).join("");
  return `<section class="panel usage-panel" aria-busy="true">
    <div class="usage-head"><h2>用量</h2><div class="tabs" role="tablist" aria-label="指标">${Object.entries(METRICS).map(([k, m]) => `<button class="tab ${k === "cost" ? "active" : ""}" type="button" tabindex="-1" aria-disabled="true">${esc(t(m.label))}</button>`).join("")}</div></div>
    <div class="kpi-strip">${Array.from({ length: 4 }, () => `<div class="kpi skeleton-kpi" aria-hidden="true"><span class="skeleton-line w35"></span><span class="skeleton-line lg w65"></span><span class="skeleton-line w55"></span></div>`).join("")}</div>
    <div class="chart-block"><div class="chart-head"><h3>用量趋势</h3></div><div class="chart-wrap"><svg class="chart-svg" viewBox="0 0 960 250" role="img" aria-label="用量趋势"><rect class="chart-blank" x="0" y="0" width="960" height="250" fill="transparent"/>${grid}</svg></div></div>
  </section>`;
}

function renderOverviewSkeleton() {
  return `<div id="onboarding-slot" class="slot"></div>
    <div id="quota-slot" class="slot">${renderQuota()}</div>
    <div id="filter-slot" class="slot">${renderFilterRow()}</div>
    <div id="usage-slot" class="slot">${usageSkeletonHtml()}</div>
    <div id="data-slot" class="slot"></div>`;
}

function errorCard(err) {
  if (err?.status === 401) {
    return `<section class="panel"><div class="empty-state"><strong>需要面板口令</strong><span>口令保存在配置目录的 .tierbend/secrets.json（或启动日志）；自动生成的客户端 Key 也在该文件</span>
      <form id="auth-form" class="auth-form">
        <input id="auth-token-input" type="password" placeholder="面板口令" autocomplete="off" aria-label="面板口令">
        <button class="btn primary" type="submit">保存并重试</button>
      </form></div></section>`;
  }
  if (err?.status === 403) {
    return `<section class="panel"><div class="empty-state"><strong>来源校验未通过</strong><span>${esc(err?.message || err)}：请从本机地址 http://127.0.0.1 打开面板</span><button class="btn" type="button" data-action="retry">重试</button></div></section>`;
  }
  return `<section class="panel"><div class="empty-state"><strong>加载失败</strong><span>${esc(err?.message || err)}</span><button class="btn" type="button" data-action="retry">重试</button></div></section>`;
}

async function renderView(silent = false) {
  const view = currentView();
  state.view = view;
  updateChrome(view);
  if (!silent) {
    viewEl.setAttribute("aria-busy", "true");
    viewEl.innerHTML = view === "overview"
      ? renderOverviewSkeleton()
      : `<div class="loading-state">加载中…</div>`;
  }
  try {
    const html = await fetchView(view);
    if (currentView() !== view) return;
    viewEl.innerHTML = html;
    state.lastRefreshAt = Date.now();
    if (view === "overview") {
      const force = state.forceQuotaRefresh === true;
      state.forceQuotaRefresh = false;
      refreshQuota(force);
    }
    if (!silent) viewEl.focus({ preventScroll: true });
  } catch (err) {
    setOnline(false);
    if (!silent) viewEl.innerHTML = errorCard(err);
    else toast(`刷新失败：${err?.message || err}`);
  } finally {
    viewEl.removeAttribute("aria-busy");
  }
  scheduleAutoRefresh();
}

function rerenderFromCache() {
  if (!state.overview || !state.usage) return;
  if (state.view === "overview") patchOverviewSlots();
}

// ---------------- actions ----------------

async function handleAction(el) {
  const action = el.dataset.action;
  if (!action) return;
  try {
    if (action === "retry") { await renderView(); return; }
    if (action === "network-probe") {
      el.disabled = true;
      try {
        const res = await api("/api/network/probe", { method: "POST" });
        const stateLabel = res?.proxy?.state === "up" ? `代理可用${res.proxy.active_url ? "：" + res.proxy.active_url : ""}` : res?.proxy?.state === "down" ? `代理不可用${res.proxy.reason ? "：" + t(res.proxy.reason) : ""}` : "已检测代理";
        toast(stateLabel);
        await refreshViewData();
      } catch (err) {
        toast(`检测失败：${err.message}`);
        el.disabled = false;
      }
      return;
    }
    if (action === "refresh" || action === "quota-refresh") {
      await refreshViewData({ manual: true, forceQuota: true });
      return;
    }
    if (action === "goto") {
      const target = el.dataset.view || "overview";
      if (location.hash === "#" + target) await renderView();
      else location.hash = "#" + target;
      return;
    }
    if (action === "dismiss-onboarding") {
      try { localStorage.setItem("tierbend-onboarding-dismissed", "1"); } catch { /* ignore */ }
      await refreshViewData();
      toast("已隐藏首次引导");
      return;
    }
    if (action === "add-provider") { await openProviderDialog(null); return; }
    if (action === "add-aggregation") {
      if (!state.aggregations) state.aggregations = await api("/api/aggregations");
      openAggregationDialog(null);
      return;
    }
    if (action === "rename-default-model") {
      startAggregationRename(el.dataset.id || "all");
      return;
    }
    if (action === "edit-aggregation") {
      if (!state.aggregations) state.aggregations = await api("/api/aggregations");
      openAggregationDialog(el.dataset.id);
      return;
    }
    if (action === "delete-aggregation") {
      const id = el.dataset.id;
      const agg = (state.aggregations?.aggregations || []).find((a) => a.id === id);
      if (!agg || agg.builtin) return;
      if (!tbConfirm(`删除聚合「${agg.name}」？已接入并使用它的 Agent 需要重新写入配置。`)) return;
      await api(`/api/aggregations/${encodeURIComponent(id)}`, { method: "DELETE" });
      toast("已删除聚合");
      state.aggregations = null;
      await refreshViewData();
      return;
    }
    if (action === "fetch-models") {
      await fetchProviderModels();
      return;
    }
    if (action === "toggle-model-menu") {
      providerUi.modelMenuOpen = !providerUi.modelMenuOpen;
      updateModelPickerDom();
      if (providerUi.modelMenuOpen) {
        setTimeout(() => ($("#pf-model-menu .model-option") || $("#pf-model-custom"))?.focus(), 20);
      }
      return;
    }
    if (action === "select-model") {
      const line = el.dataset.model || "";
      if (line) {
        providerUi.modelValue = line;
        providerUi.modelMenuOpen = false;
        updateModelPickerDom();
        $("#pf-model-trigger")?.focus();
      }
      return;
    }
    if (action === "clear-model") {
      providerUi.modelValue = "";
      updateModelPickerDom();
      $("#pf-model-trigger")?.focus();
      return;
    }
    if (action === "add-custom-model") {
      addCustomModelFromInput();
      return;
    }
    if (action === "preset-pick") {
      providerUi.presetId = el.dataset.preset || "custom";
      providerUi.step = "form";
      renderProviderDialog();
      return;
    }
    if (action === "provider-change-preset") {
      providerUi.step = "pick";
      providerUi.presetId = null;
      renderProviderDialog();
      return;
    }
    if (action === "provider-back") {
      if (!providerUi.editing && providerUi.step === "form") {
        providerUi.step = "pick";
        providerUi.presetId = null;
        renderProviderDialog();
      } else {
        const dlg = $("#provider-dialog");
        if (dlg?.open) dlg.close();
      }
      return;
    }
    if (action === "preset-category") {
      providerUi.category = el.dataset.category || "all";
      updatePresetPickerDom();
      return;
    }
    if (action === "preset-search-clear") {
      providerUi.query = "";
      const input = $("#pf-preset-search");
      if (input) { input.value = ""; input.focus(); }
      updatePresetPickerDom();
      return;
    }
    if (action === "edit-provider") {
      if (!state.config) {
        const [cfg, overview] = await Promise.all([api("/api/config"), api("/api/overview")]);
        state.config = cfg; state.overview = overview;
      }
      await openProviderDialog(el.dataset.provider);
      return;
    }
    if (action === "account-add") {
      const wrap = $("#pf-accounts");
      const n = wrap.children.length + 1;
      const baseName = ($("#pf-name")?.value || providerUi.name || providerUi.presetId || "account").trim();
      wrap.insertAdjacentHTML("beforeend", accountEditHtml({ name: `${baseName}-${n}`, max_concurrency: 3 }));
      return;
    }
    if (action === "billing-mode") {
      const next = el.dataset.billingMode || "";
      if (next === providerUi.billingMode) return;
      const options = providerUi.billingOptions || [];
      const prevOpt = options.find((o) => o.id === providerUi.billingMode) || null;
      const opt = options.find((o) => o.id === next);
      if (!opt) return;
      const applyIfDefault = (sel, currentDefault, nextValue) => {
        const field = $(sel);
        if (!field) return;
        if (field.value === (currentDefault || "") || !field.value) field.value = nextValue || "";
      };
      applyIfDefault("#pf-name", prevOpt?.provider_name || "", opt.provider_name || "");
      applyIfDefault("#pf-wire", prevOpt?.wire || "", opt.wire || "");
      applyIfDefault("#pf-base", prevOpt?.base_url || "", opt.base_url || "");
      applyIfDefault("#pf-usage-url", prevOpt?.usage_url || "", opt.usage_url || "");
      providerUi.billingMode = next;
      const hidden = $("#pf-billing-mode");
      if (hidden) hidden.value = next;
      $$("[data-action='billing-mode']").forEach((btn) => {
        const active = btn.dataset.billingMode === next;
        btn.classList.toggle("active", active);
        btn.setAttribute("aria-checked", active ? "true" : "false");
      });
      const hint = $(".billing-mode-field .field-hint");
      if (hint) hint.textContent = opt.hint || "";
      return;
    }
    if (action === "account-remove") {
      const row = el.closest(".account-edit");
      if ($("#pf-accounts").children.length <= 1) { toast("至少保留一个账号"); return; }
      row.remove();
      return;
    }
    if (action === "toggle-account") {
      const account = el.dataset.account;
      const enable = el.dataset.enable === "true";
      el.disabled = true;
      await api(`/api/accounts/${encodeURIComponent(account)}/${enable ? "enable" : "disable"}`, { method: "POST" });
      toast(enable ? `已启用 ${account}` : `已停用 ${account}`);
      await refreshViewData();
      return;
    }
    if (action === "clear-cooldown") {
      const account = el.dataset.account;
      el.disabled = true;
      await api(`/api/accounts/${encodeURIComponent(account)}/cooldown/clear`, { method: "POST" });
      toast(`已清除 ${account} 冷却`);
      await refreshViewData();
      return;
    }
    if (action === "observe-open") {
      const account = el.dataset.account;
      $("#observe-account").value = account;
      $("#observe-used").value = "";
      const dialog = $("#observe-dialog");
      if (typeof dialog.showModal === "function") dialog.showModal(); else dialog.setAttribute("open", "");
      setTimeout(() => $("#observe-used").focus(), 30);
      return;
    }
    if (action === "agent-config") {
      openAgentConfigDialog(el.dataset.agent);
      return;
    }
    if (action === "agent-toggle") {
      const id = el.dataset.agent;
      const enabled = el.dataset.enabled === "true";
      const agent = (state.agentsData?.agents || []).find((a) => a.id === id);
      const model = agent?.model || "";
      const aggregation = agent?.aggregation || "all";
      el.disabled = true;
      try {
        if (!enabled && !(await checkNewAgentReady(id, model, aggregation))) return;
        const body = enabled ? {} : { model, aggregation };
        const preview = await api(`/api/agents/${encodeURIComponent(id)}/${enabled ? "disable" : "enable"}`, { method: "POST", body: JSON.stringify(body) });
        openAgentDialog(id, enabled ? "disable" : "enable", preview, enabled ? "" : model, aggregation);
      } finally {
        if (el.isConnected) el.disabled = false;
      }
      return;
    }
    if (action === "agent-resync") {
      const id = el.dataset.agent;
      const agent = (state.agentsData?.agents || []).find((a) => a.id === id);
      const model = agent?.model || "";
      const aggregation = agent?.aggregation || "all";
      el.disabled = true;
      try {
        const preview = await api(`/api/agents/${encodeURIComponent(id)}/enable`, { method: "POST", body: JSON.stringify({ model, aggregation }) });
        openAgentDialog(id, "enable", preview, model, aggregation);
      } finally {
        if (el.isConnected) el.disabled = false;
      }
      return;
    }
    if (action === "export-requests") {
      const csv = await api("/api/requests?format=csv&limit=5000");
      const blob = new Blob([csv], { type: "text/csv;charset=utf-8" });
      const url = URL.createObjectURL(blob);
      const a = document.createElement("a");
      a.href = url;
      a.download = `tierbend-requests-${new Date().toISOString().slice(0, 10)}.csv`;
      document.body.appendChild(a);
      a.click();
      a.remove();
      URL.revokeObjectURL(url);
      toast("已导出请求 CSV");
      return;
    }
    if (action === "prune-requests") {
      const keep = Number(state.config?.server?.log_retention_days) > 0 ? Number(state.config.server.log_retention_days) : 30;
      if (!tbConfirm(`确认删除超过 ${keep} 天的请求日志？`)) return;
      const res = await api("/api/maintenance/prune", { method: "POST", body: JSON.stringify({ keep_days: keep }) });
      toast(`已清理 ${res?.deleted ?? 0} 条日志`);
      await refreshViewData();
      return;
    }
  } catch (err) {
    toast(`操作失败：${err.message}`);
    if (el.isConnected) el.disabled = false;
  }
}

function handleChartClick(event) {
  const seg = event.target.closest?.(".chart-seg");
  if (seg) {
    const acc = seg.dataset.chartAccount;
    state.selectedAccount = state.selectedAccount === acc ? null : acc;
    rerenderFromCache();
    return;
  }
  if (event.target.closest?.(".chart-svg") || event.target.closest?.(".chart-blank")) {
    if (state.selectedAccount) {
      state.selectedAccount = null;
      rerenderFromCache();
    }
  }
}

function showChartTip(event) {
  const tip = $("#chart-tip");
  if (!tip) return;
  const poolBar = event.target.closest?.(".pool-bar");
  if (poolBar) {
    let d = null;
    try { d = JSON.parse(poolBar.dataset.poolTip || "null"); } catch { d = null; }
    if (!d || !Array.isArray(d.rows)) { tip.hidden = true; return; }
    const rows = d.rows.map((r) => `<div class="tip-row"><span class="tip-dot" style="background:${colorFor(r.name)}"></span><span class="tip-name">${esc(r.name)}</span><span class="tip-val">${Number(r.consumed || 0).toFixed(2)}%</span></div>`).join("");
    tip.innerHTML = `<strong>${esc(d.label || "")}</strong><div class="tip-row"><span class="tip-dot" style="background:${POOL_GRADIENT[0]}"></span><span class="tip-name">合计</span><span class="tip-val">${Number(d.total || 0).toFixed(2)}%</span></div>${rows}`;
    tip.hidden = false;
    const x = Math.min(window.innerWidth - 275, event.clientX + 12);
    const y = Math.min(window.innerHeight - 180, Math.max(8, event.clientY - 40));
    tip.style.left = `${x}px`;
    tip.style.top = `${y}px`;
    return;
  }
  const seg = event.target.closest?.(".chart-seg");
  if (!seg) { tip.hidden = true; return; }
  const b = state.usage?.buckets?.[Number(seg.dataset.chartBucket)];
  const metric = seg.dataset.chartMetric || "tokens";
  const val = Number(seg.dataset.chartValue) || 0;
  const name = seg.dataset.chartAccount || "";
  tip.innerHTML = `<strong>${esc(name)}</strong><br>${esc(b?.label || "")} · ${esc(t(METRICS[metric]?.label || metric))} ${esc(METRICS[metric]?.fmt ? METRICS[metric].fmt(val) : fmtNum(val))}`;
  tip.hidden = false;
  const x = Math.min(window.innerWidth - 270, event.clientX + 12);
  const y = Math.max(8, event.clientY - 54);
  tip.style.left = `${x}px`;
  tip.style.top = `${y}px`;
}

function bindEvents() {
  window.addEventListener("hashchange", () => renderView());
  $("#refresh-btn").addEventListener("click", async () => {
    await refreshViewData({ manual: true, forceQuota: true });
  });

  document.addEventListener("click", async (event) => {
    const closeBtn = event.target.closest?.("[data-close]");
    if (closeBtn) {
      const dlg = document.getElementById(closeBtn.dataset.close);
      if (dlg?.open) dlg.close();
      return;
    }
    const copyEl = event.target.closest?.("[data-copy]");
    if (copyEl) { copyText(copyEl.dataset.copy); return; }

    const metricEl = event.target.closest?.("[data-usage-metric]");
    if (metricEl) {
      state.metric = metricEl.dataset.usageMetric;
      rerenderFromCache();
      return;
    }
    const tabEl = event.target.closest?.("[data-table-tab]");
    if (tabEl) {
      state.tableTab = tabEl.dataset.tableTab;
      rerenderFromCache();
      return;
    }
    const appFilterEl = event.target.closest?.("[data-filter-app]");
    if (appFilterEl) {
      const nextApp = appFilterEl.dataset.filterApp || "";
      if (nextApp !== state.filters.app) {
        state.filters.provider = "";
        state.filters.model = "";
      }
      state.filters.app = nextApp;
      state.selectedAccount = null;
      await reloadUsage();
      return;
    }
    const legendEl = event.target.closest?.("[data-legend-account]");
    if (legendEl) {
      const acc = legendEl.dataset.legendAccount || null;
      state.selectedAccount = acc && state.selectedAccount === acc ? null : acc;
      rerenderFromCache();
      return;
    }
    if (event.target.closest?.(".chart-wrap")) {
      handleChartClick(event);
      return;
    }
    const poolAxisEl = event.target.closest?.("[data-pool-axis]");
    if (poolAxisEl) {
      state.poolAxis = poolAxisEl.dataset.poolAxis;
      await ensureQuotaView();
      return;
    }
    const tierbendRangeEl = event.target.closest?.("[data-tierbend-range]");
    if (tierbendRangeEl) {
      state.tierbendRange = tierbendRangeEl.dataset.tierbendRange;
      const slot = document.getElementById("quota-slot");
      if (slot && !slot.hidden) slot.innerHTML = renderQuota();
      return;
    }
    if (providerUi.modelMenuOpen && !event.target.closest?.(".model-picker")) {
      providerUi.modelMenuOpen = false;
      updateModelPickerDom();
    }
    const actionEl = event.target.closest?.("[data-action]");
    if (actionEl) await handleAction(actionEl);
  });

  viewEl.addEventListener("mousemove", (event) => {
    showQuotaTip(event);
    showChartTip(event);
  });
  viewEl.addEventListener("mouseleave", () => {
    $("#chart-tip").hidden = true;
    $("#quota-tip").hidden = true;
  });
  viewEl.addEventListener("mouseout", (e) => {
    const rel = e.relatedTarget;
    if (!rel?.closest?.(".chart-seg") && !rel?.closest?.(".pool-bar")) $("#chart-tip").hidden = true;
    if (!rel?.closest?.(".quota-card")) $("#quota-tip").hidden = true;
  });
  viewEl.addEventListener("focusin", (event) => {
    const card = event.target.closest?.(".quota-card");
    const tip = $("#quota-tip");
    if (!card || !tip) return;
    const acc = (state.quota?.accounts || []).find((a) => a.name === card.dataset.account);
    if (!acc) return;
    tip.dataset.account = acc.name;
    tip.innerHTML = quotaTipHtml(acc);
    tip.hidden = false;
    const rect = card.getBoundingClientRect();
    placeQuotaTip(tip, rect.left, rect.bottom + 8);
  });
  viewEl.addEventListener("focusout", (event) => {
    if (event.target.closest?.(".quota-card")) $("#quota-tip").hidden = true;
  });

  $("#provider-form").addEventListener("submit", async (event) => {
    event.preventDefault();
    if (providerUi.step === "pick" && !providerUi.editing) return;
    const dialog = $("#provider-dialog");
    const original = dialog.dataset.provider;
    let payload;
    try {
      payload = collectProviderPayload();
    } catch (err) {
      toast(err.message);
      return;
    }
    if (!payload.name || !payload.base_url) { toast("名称和 Base URL 必填"); return; }
    const submit = event.submitter || $("#provider-form button[type=submit]");
    if (submit) submit.disabled = true;
    try {
      if (original) {
        await api(`/api/providers/${encodeURIComponent(original)}`, { method: "PUT", body: JSON.stringify(payload) });
        toast("已保存");
      } else {
        const res = await api("/api/providers", { method: "POST", body: JSON.stringify(payload) });
        const added = Array.isArray(res?.added_accounts) ? res.added_accounts.filter(Boolean) : [];
        if (res?.appended) {
          toast(added.length ? `已添加到现有供应商 ${res.name}：${added.join("、")}` : `已添加到现有供应商 ${res.name}`);
        } else {
          toast("已添加");
        }
      }
      dialog.close();
      state.config = null;
      state.presets = null;
      await refreshViewData();
    } catch (err) {
      toast(`保存失败：${err.message}`);
    } finally {
      if (submit) submit.disabled = false;
    }
  });

  $("#aggregation-form").addEventListener("submit", async (event) => {
    event.preventDefault();
    const id = $("#agg-id").value.trim();
    const name = $("#agg-name").value.trim();
    if (!name) { toast("聚合名称必填"); return; }
    const providers = [];
    const accounts = {};
    let missingAccounts = "";
    $$("#agg-providers .agg-provider-option").forEach((row) => {
      const pcheck = $(".agg-provider-check", row);
      if (!pcheck?.checked) return;
      const pname = row.dataset.provider || pcheck.value;
      const picks = $$("[data-agg-account]", row).filter((el) => el.checked).map((el) => el.value);
      if (!picks.length) { missingAccounts = pname; return; }
      providers.push(pname);
      accounts[pname] = picks;
    });
    if (missingAccounts) { toast(`供应商 ${missingAccounts} 至少选择一个账号，或取消勾选该供应商`); return; }
    if (!providers.length) { toast("至少选择一个供应商"); return; }
    const submit = event.submitter || $("#aggregation-form button[type=submit]");
    if (submit) submit.disabled = true;
    try {
      if (id) await api(`/api/aggregations/${encodeURIComponent(id)}`, { method: "PUT", body: JSON.stringify({ name, providers, accounts }) });
      else await api("/api/aggregations", { method: "POST", body: JSON.stringify({ name, providers, accounts }) });
      $("#aggregation-dialog").close();
      toast(id ? "已保存聚合" : "已创建聚合");
      state.aggregations = null;
      await refreshViewData();
    } catch (err) {
      toast(`保存失败：${err.message}`);
    } finally {
      if (submit) submit.disabled = false;
    }
  });

  $("#agg-delete").addEventListener("click", async () => {
    const id = $("#agg-id").value.trim();
    if (!id || !tbConfirm("确认删除该聚合？")) return;
    try {
      await api(`/api/aggregations/${encodeURIComponent(id)}`, { method: "DELETE" });
      $("#aggregation-dialog").close();
      toast("已删除聚合");
      state.aggregations = null;
      await refreshViewData();
    } catch (err) { toast(`删除失败：${err.message}`); }
  });

  $("#provider-delete").addEventListener("click", async () => {
    const dialog = $("#provider-dialog");
    const name = dialog.dataset.provider;
    if (!name || !tbConfirm(`删除供应商 ${name}？`)) return;
    try {
      await api(`/api/providers/${encodeURIComponent(name)}`, { method: "DELETE" });
      dialog.close();
      toast("已删除");
      state.config = null;
      await refreshViewData();
    } catch (err) { toast(`删除失败：${err.message}`); }
  });

  $("#observe-form").addEventListener("submit", async (event) => {
    event.preventDefault();
    const account = $("#observe-account").value;
    const usedRaw = $("#observe-used").value;
    if (!account || usedRaw === "") return;
    const btn = event.submitter || $("#observe-form button[type=submit]");
    if (btn) btn.disabled = true;
    try {
      const res = await api("/api/quota/observe", { method: "POST", body: JSON.stringify({ account, used: Number(usedRaw) }) });
      $("#observe-dialog").close();
      const k = res?.calibration?.k;
      toast(`已校准${k != null ? ` · k=${Number(k).toPrecision(4)}` : ""}`);
      await refreshViewData();
    } catch (err) {
      toast(`校准失败：${err.message}`);
    } finally {
      if (btn) btn.disabled = false;
    }
  });

  $("#agent-config-form").addEventListener("submit", async (event) => {
    event.preventDefault();
    const id = state.agentConfig?.id;
    if (!id) return;
    const agent = (state.agentsData?.agents || []).find((a) => a.id === id);
    const fields = Array.isArray(agent?.config_fields) ? agent.config_fields : [];
    const aggregation = $("#agent-config-aggregation")?.value || "all";
    const model = $("#agent-config-model")?.value || "";
    const payload = { aggregation, model, config_path: $("#agent-config-path")?.value ?? "" };
    for (const [field, key] of [
      ["haiku_model", "haiku"],
      ["sonnet_model", "sonnet"],
      ["opus_model", "opus"],
      ["fable_model", "fable"],
    ]) {
      if (fields.includes(field)) payload[field] = $(`#agent-config-${key}`)?.value || "";
    }
    if (fields.includes("context_window")) {
      const n = Number($("#agent-config-context")?.value);
      if (!Number.isFinite(n) || n < 1024 || n > 10000000) {
        toast("上下文上限需在 1024 到 10000000 tokens 之间");
        return;
      }
      payload.context_window = Math.round(n);
    }
    const btn = event.submitter || $("#agent-config-form button[type=submit]");
    if (btn) btn.disabled = true;
    try {
      await api(`/api/agents/${encodeURIComponent(id)}/config`, { method: "PUT", body: JSON.stringify(payload) });
      const dialog = $("#agent-config-dialog");
      if (dialog?.open) dialog.close(); else dialog?.removeAttribute("open");
      state.agentConfig = null;
      await refreshViewData();
      toast("已保存 Agent 配置");
      if (agent?.enabled) {
        const preview = await api(`/api/agents/${encodeURIComponent(id)}/enable`, { method: "POST", body: JSON.stringify({ model, aggregation }) });
        openAgentDialog(id, "enable", preview, model, aggregation);
      }
    } catch (err) {
      toast(`保存失败：${err.message}`);
    } finally {
      if (btn) btn.disabled = false;
    }
  });

  $("#agent-form").addEventListener("submit", async (event) => {
    event.preventDefault();
    const pending = state.agentPending;
    if (!pending) return;
    const btn = $("#agent-confirm-btn");
    if (btn) btn.disabled = true;
    try {
      if (pending.action === "enable" && !pending.resync && !(await checkNewAgentReady(pending.id, pending.model, pending.aggregation))) {
        if (btn) btn.disabled = false;
        return;
      }
      const payload = { confirm: true, force: Boolean(pending.force) };
      if (pending.action === "enable") {
        payload.model = pending.model || "";
        payload.aggregation = pending.aggregation || "all";
      }
      const res = await api(`/api/agents/${encodeURIComponent(pending.id)}/${pending.action}`, {
        method: "POST",
        body: JSON.stringify(payload),
      });
      const name = (state.agentsData?.agents || []).find((a) => a.id === pending.id)?.name || pending.id;
      $("#agent-dialog").close();
      state.agentPending = null;
      toast(pending.action === "enable" ? (pending.resync ? `${name} 已更新` : `${name} 已接入`) : `${name} 已关闭`);
      await refreshViewData();
      return res;
    } catch (err) {
      if (pending.action === "disable" && !pending.force) {
        pending.force = true;
        $("#agent-dialog-body").insertAdjacentHTML("beforeend", `<div class="notice warn">${esc(err.message)}</div>`);
        if (btn) { btn.textContent = "强制恢复"; btn.disabled = false; }
        return;
      }
      toast(`操作失败：${err.message}`);
      if (btn) btn.disabled = false;
    }
  });

  document.addEventListener("submit", async (event) => {
    if (event.target.id === "auth-form") {
      event.preventDefault();
      saveToken($("#auth-token-input").value.trim());
      toast("已保存口令");
      await renderView();
      return;
    }
    if (event.target.id === "pricing-form") {
      event.preventDefault();
      const btn = event.submitter;
      if (btn) btn.disabled = true;
      try {
        const rateFields = ["input_per_million", "output_per_million", "cache_read_per_million", "cache_create_per_million"];
        const readRates = (row) => {
          const out = {};
          for (const f of rateFields) {
            const raw = row.querySelector(`[data-price-field="${f}"]`).value.trim();
            if (raw === "") throw new Error(`计价字段 ${f} 不能为空`);
            const v = Number(raw);
            if (!Number.isFinite(v) || v < 0) throw new Error(`计价字段 ${f} 必须是非负数`);
            out[f] = v;
          }
          return out;
        };
        let def = null;
        const models = {};
        $$("#pricing-form .price-row[data-price-model]").forEach((row) => {
          const name = row.dataset.priceModel;
          if (name === "__default__") def = readRates(row);
          else models[name] = readRates(row);
        });
        await api("/api/pricing", {
          method: "PUT",
          body: JSON.stringify({
            currency: $("#price-currency").value.trim(),
            currency_symbol: $("#price-symbol").value.trim(),
            unit: $("#price-unit").value.trim(),
            default: def,
            models,
          }),
        });
        toast("已保存计价");
        state.config = null;
        await refreshViewData();
      } catch (err) {
        toast(`保存失败：${err.message}`);
        if (btn) btn.disabled = false;
      }
      return;
    }
    if (event.target.id === "server-form") {
      event.preventDefault();
      const host = $("#set-host").value.trim();
      const port = Number($("#set-port").value);
      const client_key = $("#set-client-key").value.trim();
      const default_model = $("#set-default-model")?.value || "";
      if (!host) { toast("监听地址不能为空"); return; }
      if (!Number.isInteger(port) || port < 1 || port > 65535) { toast("端口必须在 1 到 65535 之间"); return; }
      if (!client_key) { toast("客户端 API Key 不能为空"); return; }
      const btn = event.submitter;
      if (btn) btn.disabled = true;
      try {
        const res = await api("/api/config", { method: "PUT", body: JSON.stringify({ host, port, client_key, default_model }) });
        toast(res?.restart_required ? "已保存接口配置；监听地址/端口需重启 Tierbend 生效" : "已保存接口配置");
        await refreshViewData();
      } catch (err) {
        toast(`保存失败：${err.message}`);
        if (btn) btn.disabled = false;
      }
      return;
    }
    if (event.target.id === "network-form") {
      event.preventDefault();
      const payload = {
        mode: $("#set-proxy-mode").value,
        url: $("#set-proxy-url").value.trim(),
        candidates: $("#set-proxy-candidates").value.split(/\r?\n/).map((s) => s.trim()).filter(Boolean),
        ports: $("#set-proxy-ports").value.split(/[,\s]+/).map((s) => Number(s.trim())).filter((n) => Number.isInteger(n) && n > 0 && n < 65536),
        probe_url: $("#set-proxy-probe-url").value.trim(),
        failure_probe_debounce_seconds: Math.max(0, Math.floor(Number($("#set-proxy-debounce").value) || 0)),
        probe_timeout_seconds: Math.max(0.1, Number($("#set-proxy-timeout").value) || 2.5),
      };
      const btn = event.submitter;
      const buttons = $$("#network-form button");
      buttons.forEach((b) => { b.disabled = true; });
      try {
        await api("/api/network", { method: "PUT", body: JSON.stringify(payload) });
        toast("已保存本地代理");
        await refreshViewData();
      } catch (err) {
        toast(`保存失败：${err.message}`);
        buttons.forEach((b) => { b.disabled = false; });
        if (btn) btn.disabled = false;
      }
    }
    if (event.target.id === "quota-policy-form") {
      event.preventDefault();
      const hardRaw = $("#set-hard-threshold").value.trim();
      if (hardRaw === "") { toast("硬阈值不能为空"); return; }
      const hard = Number(hardRaw);
      if (!Number.isFinite(hard) || hard < 0 || hard > 100) { toast("硬阈值必须在 0 到 100 之间"); return; }
      const btn = event.submitter;
      if (btn) btn.disabled = true;
      try {
        await api("/api/config", {
          method: "PUT",
          body: JSON.stringify({ quota_hard_floor: hard / 100 }),
        });
        toast("已保存额度阈值");
        await refreshViewData();
      } catch (err) {
        toast(`保存失败：${err.message}`);
        if (btn) btn.disabled = false;
      }
      return;
    }
    if (event.target.id === "language-form") {
      event.preventDefault();
      const lang = $("#set-language").value;
      const btn = event.submitter;
      if (btn) btn.disabled = true;
      try {
        await api("/api/config", { method: "PUT", body: JSON.stringify({ language: lang }) });
        toast("已保存");
        setTimeout(() => location.reload(), 150);
      } catch (err) {
        toast(`保存失败：${err.message}`);
        if (btn) btn.disabled = false;
      }
      return;
    }
    if (event.target.id === "token-form") {
      event.preventDefault();
      saveToken($("#token-input").value.trim());
      toast("已保存口令");
    }
  });

  document.addEventListener("change", async (event) => {
    if (event.target?.id === "set-language") {
      const lang = event.target.value;
      try {
        await api("/api/config", { method: "PUT", body: JSON.stringify({ language: lang }) });
        location.reload();
      } catch (err) {
        toast(`保存失败：${err.message}`);
      }
      return;
    }
    if (event.target?.id === "pf-reasoning") {
      const enabled = event.target.value !== "false";
      $$("#pf-reasoning-levels input[type=checkbox]").forEach((el) => { el.disabled = !enabled; });
      const defSel = $("#pf-default-reasoning");
      if (defSel) defSel.disabled = !enabled;
      return;
    }
    if (event.target?.id === "pool-view-select") {
      state.poolView = event.target.value === "progress" ? "progress" : "usage";
      const slot = document.getElementById("quota-slot");
      if (slot && !slot.hidden) slot.innerHTML = renderQuota();
      if (state.poolView === "progress") {
        const key = `${state.poolWindow}:month`;
        const cached = state.quotaHistory?.[key];
        if (!cached || cached.error) {
          await loadQuotaHistory(state.poolWindow, "month");
          if (currentView() === "overview") {
            const next = document.getElementById("quota-slot");
            if (next && !next.hidden) next.innerHTML = renderQuota();
          }
        }
      }
      document.getElementById("pool-view-select")?.focus();
      return;
    }
    const aggProviderCb = event.target?.closest?.(".agg-provider-check");
    if (aggProviderCb) {
      const row = aggProviderCb.closest(".agg-provider-option");
      const accountCbs = $$("[data-agg-account]", row);
      accountCbs.forEach((cb) => { cb.disabled = !aggProviderCb.checked; });
      if (aggProviderCb.checked && !accountCbs.some((cb) => cb.checked)) {
        accountCbs.forEach((cb) => { cb.checked = true; });
      }
      return;
    }
    if (event.target?.id === "agent-config-aggregation") {
      refreshAgentConfigModels(event.target.value);
      return;
    }
    if (event.target?.id === "agent-config-model") {
      const agg = agentAggList(state.agentsData || {}).find((g) => g.id === ($("#agent-config-aggregation")?.value || "all"));
      const def = event.target.value || agg?.default_model || state.agentsData?.default_model || "-";
      ["haiku", "sonnet", "opus", "fable"].forEach((key) => {
        const sel = $(`#agent-config-${key}`);
        if (sel?.options?.[0]) sel.options[0].textContent = `跟随默认模型 (${def})`;
      });
      return;
    }
    const id = event.target?.id || "";
    if (!["stats-range", "stats-provider", "stats-model", "stats-status"].includes(id)) return;
    if (id === "stats-range") state.usageRange = event.target.value;
    if (id === "stats-provider") {
      if (state.filters.provider !== event.target.value) state.filters.model = "";
      state.filters.provider = event.target.value;
    }
    if (id === "stats-model") state.filters.model = event.target.value;
    if (id === "stats-status") state.filters.ok = event.target.value;
    state.selectedAccount = null;
    await reloadUsage();
  });

  const drawer = $("#nav-drawer");
  const menuOpen = $("#menu-open");
  const closeDrawer = () => { if (drawer.open) drawer.close(); menuOpen.setAttribute("aria-expanded", "false"); };
  menuOpen.addEventListener("click", () => {
    if (typeof drawer.showModal === "function") drawer.showModal(); else drawer.setAttribute("open", "");
    menuOpen.setAttribute("aria-expanded", "true");
  });
  $("#menu-close").addEventListener("click", closeDrawer);
  drawer.addEventListener("click", (e) => { if (e.target === drawer) closeDrawer(); });
  $$("a", drawer).forEach((a) => a.addEventListener("click", closeDrawer));

  document.addEventListener("input", (event) => {
    if (event.target?.id === "pf-preset-search") {
      providerUi.query = event.target.value;
      updatePresetPickerDom();
      return;
    }
    if (event.target?.dataset?.field !== "max_concurrency") return;
    const out = event.target.closest(".account-edit")?.querySelector("[data-concurrency-out]");
    if (out) out.textContent = event.target.value;
  });

  document.addEventListener("keydown", (event) => {
    if (event.target?.id === "pf-model-custom" && event.key === "Enter") {
      event.preventDefault();
      addCustomModelFromInput();
      return;
    }
    if (event.key === "Escape" && providerUi.modelMenuOpen) {
      event.preventDefault();
      providerUi.modelMenuOpen = false;
      updateModelPickerDom();
      $("#pf-model-trigger")?.focus();
      return;
    }
    if (event.target?.id !== "pf-preset-search") return;
    if (event.key === "Escape" && providerUi.query) {
      event.preventDefault();
      event.target.value = "";
      providerUi.query = "";
      updatePresetPickerDom();
    } else if (event.key === "Enter") {
      event.preventDefault();
    }
  });

  document.addEventListener("visibilitychange", () => {
    if (document.visibilityState !== "visible") return;
    if (!AUTO_REFRESH_VIEWS.has(currentView())) return;
    if (Date.now() - state.lastRefreshAt >= AUTO_REFRESH_MS) refreshViewData({ manual: false });
  });
}

const AUTO_REFRESH_MS = 5 * 60 * 1000;
const AUTO_REFRESH_VIEWS = new Set(["overview", "providers", "aggregations", "agents"]);

function canAutoRefresh() {
  if (document.visibilityState !== "visible") return false;
  if (document.querySelector("dialog[open]")) return false;
  const active = document.activeElement;
  if (active && (["INPUT", "TEXTAREA", "SELECT"].includes(active.tagName) || active.isContentEditable)) return false;
  return AUTO_REFRESH_VIEWS.has(currentView());
}

function scheduleAutoRefresh() {
  clearTimeout(state.autoRefreshTimer);
  state.autoRefreshTimer = null;
  if (!AUTO_REFRESH_VIEWS.has(currentView())) return;
  state.autoRefreshTimer = setTimeout(async () => {
    state.autoRefreshTimer = null;
    if (!canAutoRefresh() || Date.now() - state.lastRefreshAt < AUTO_REFRESH_MS) {
      scheduleAutoRefresh();
      return;
    }
    await refreshViewData();
  }, AUTO_REFRESH_MS);
}

(async () => {
  await tbInitI18n();
  tbTranslateNode(document.body);
  tbInstallObserver();
  bindEvents();
  await renderView();
})();
