/**
 * Scolta — AI-powered search with Pagefind integration.
 *
 * All site-specific references removed. Configuration is read from
 * window.scolta, which the host page must set before loading this script.
 *
 * Optional window.scolta properties (each falls back to the default shown):
 *   scoring: { ... }        — Scoring parameters (see CONFIG below for keys)
 *   endpoints: {             — API endpoint paths. The defaults are the routes
 *                              the kernel serves, so a site needs no config here.
 *     expand: '/api/v1/search/expand',
 *     summarize: '/api/v1/search/summarize',
 *     followup: '/api/v1/search/followup',
 *   }
 *   pagefindPath: '/pagefind/pagefind.js'  — Path to Pagefind JS
 *   siteName: 'My Site'                    — Display name for the site
 *   container: '#scolta-search'            — CSS selector for the search container
 *   allowedLinkDomains: []                 : domains allowed for http(s) links in a summary
 *                                            (empty = allow any domain). A same-site path
 *                                            always renders; a javascript:/data:/other-origin
 *                                            protocol-relative URL never does, regardless of
 *                                            this setting.
 *   disclaimer: ''                         — Disclaimer text below AI summary (empty = none)
 *
 * Entry point: Scolta.init(containerSelector)
 *
 * SCORING ALGORITHM: Preserved exactly from the original implementation.
 *   - Recency decay: exponential boost for new content, penalty for old
 *   - Title match boost: word-boundary matching, all-terms multiplier
 *   - Content match boost: word-boundary matching against excerpt
 *   - Expanded-term weight decay: 0.7 → 0.65 → 0.60 → ... min 0.4
 *   - Jaccard deduplication: 0.7 threshold on title word overlap
 *   - OR fallback: if AND search returns <5 results, search each term individually
 *   - Parallel data loading: all .data() calls across all searches in one Promise.all()
 *   - Dual scoring: expanded results scored vs source term AND original query, higher wins
 */

(function (global) {
  'use strict';

  // The words this script shows, in the page's language: trovatoText looks
  // the English source up in the table the server renders into the page,
  // and returns the source where there is none. {name} placeholders are
  // filled from args.
  const tr = (source, args) => (global.trovatoText ? global.trovatoText(source, args) : String(source).replace(/\{([a-z_]+)\}/g, (m, k) => (args && Object.prototype.hasOwnProperty.call(args, k) ? String(args[k]) : m)));

  // The follow-up counter's words for `n` questions left.
  function remainingText(n) {
    return n === 1
      ? tr('{count} follow-up remaining', { count: n })
      : tr('{count} follow-ups remaining', { count: n });
  }

  // ==========================================================================
  // CONFIGURATION — read from window.scolta.scoring, with defaults matching
  // the original implementation exactly.
  // ==========================================================================
  function getConfig() {
    const s = (global.scolta && global.scolta.scoring) || {};
    return {
      // Recency scoring
      RECENCY_BOOST_MAX: s.RECENCY_BOOST_MAX ?? 0.5,
      RECENCY_HALF_LIFE_DAYS: s.RECENCY_HALF_LIFE_DAYS ?? 365,
      RECENCY_PENALTY_AFTER_DAYS: s.RECENCY_PENALTY_AFTER_DAYS ?? 1825,
      RECENCY_MAX_PENALTY: s.RECENCY_MAX_PENALTY ?? 0.3,

      // Title/content match scoring
      TITLE_MATCH_BOOST: s.TITLE_MATCH_BOOST ?? 1.0,
      TITLE_ALL_TERMS_MULTIPLIER: s.TITLE_ALL_TERMS_MULTIPLIER ?? 1.5,
      CONTENT_MATCH_BOOST: s.CONTENT_MATCH_BOOST ?? 0.4,

      // Display
      EXCERPT_LENGTH: s.EXCERPT_LENGTH ?? 300,
      RESULTS_PER_PAGE: s.RESULTS_PER_PAGE ?? 10,
      MAX_PAGEFIND_RESULTS: s.MAX_PAGEFIND_RESULTS ?? 50,

      // AI features
      AI_EXPAND_QUERY: s.AI_EXPAND_QUERY ?? true,
      AI_SUMMARIZE: s.AI_SUMMARIZE ?? true,
      AI_SUMMARY_TOP_N: s.AI_SUMMARY_TOP_N ?? 5,
      EXPAND_PRIMARY_WEIGHT: s.EXPAND_PRIMARY_WEIGHT ?? 0.7,
      AI_MAX_FOLLOWUPS: s.AI_MAX_FOLLOWUPS ?? 3,

      // Item type machine name -> score multiplier; a type not listed is 1.
      TYPE_BOOSTS: s.TYPE_BOOSTS ?? {},
      // { boost, pages: [{ keyword, path }] }: a query containing a keyword as
      // a whole word multiplies the result at its path by the boost.
      PRIORITY_PAGES: s.PRIORITY_PAGES ?? { boost: 10, pages: [] },
    };
  }

  // The kernel serves these three (crates/kernel/src/routes/api_search.rs). The
  // defaults used to name the retired trovato_scolta plugin's own namespace, whose
  // routes never registered, so anything relying on the defaults got a 404 and
  // only pages overriding all three worked.
  function getEndpoints() {
    const e = (global.scolta && global.scolta.endpoints) || {};
    return {
      expand: e.expand || '/api/v1/search/expand',
      summarize: e.summarize || '/api/v1/search/summarize',
      followup: e.followup || '/api/v1/search/followup',
    };
  }

  function getSiteName() {
    return (global.scolta && global.scolta.siteName) || 'this site';
  }

  function getAllowedLinkDomains() {
    return (global.scolta && global.scolta.allowedLinkDomains) || [];
  }

  function getDisclaimer() {
    return (global.scolta && global.scolta.disclaimer) || '';
  }

  // ==========================================================================
  // STOPWORDS — filter before Pagefind search and LLM expansion.
  // Ported from tag1.com search. Pagefind ANDs all query words, so "who is
  // Loreen Babcock" fails because pages rarely contain "who" + "is" + both
  // name words. Stripping stopwords turns it into "Loreen Babcock" which works.
  // ==========================================================================
  const STOPWORDS = new Set([
    // Articles
    'a', 'an', 'the',
    // Personal pronouns
    'i', 'me', 'my', 'myself', 'mine', 'we', 'us', 'our', 'ours', 'ourselves',
    'you', 'your', 'yours', 'yourself', 'yourselves',
    'he', 'him', 'his', 'himself', 'she', 'her', 'hers', 'herself',
    'it', 'its', 'itself', 'they', 'them', 'their', 'theirs', 'themselves',
    'one', 'ones',
    // Demonstrative & relative pronouns
    'this', 'that', 'these', 'those', 'who', 'whom', 'whose', 'which', 'what',
    // Prepositions
    'about', 'above', 'across', 'after', 'against', 'along', 'among', 'around',
    'at', 'before', 'behind', 'below', 'beneath', 'beside', 'besides', 'between',
    'beyond', 'by', 'despite', 'down', 'during', 'except', 'for', 'from',
    'in', 'inside', 'into', 'like', 'near', 'of', 'off', 'on', 'onto',
    'out', 'outside', 'over', 'past', 'per', 'since', 'through', 'throughout',
    'to', 'toward', 'towards', 'under', 'underneath', 'until', 'up', 'upon',
    'with', 'within', 'without',
    // Conjunctions
    'and', 'but', 'or', 'nor', 'so', 'yet', 'both', 'either', 'neither',
    'although', 'because', 'however', 'if', 'once', 'than',
    'though', 'unless', 'when', 'whenever', 'where', 'wherever', 'while', 'whether',
    // Auxiliary & modal verbs
    'am', 'is', 'are', 'was', 'were', 'be', 'been', 'being',
    'have', 'has', 'had', 'having', 'do', 'does', 'did', 'doing', 'done',
    'will', 'would', 'shall', 'should', 'can', 'could', 'may', 'might', 'must', 'ought',
    // Contractions (punctuation-stripped)
    'dont', 'doesnt', 'didnt', 'isnt', 'arent', 'wasnt', 'werent',
    'wont', 'wouldnt', 'shouldnt', 'couldnt', 'cant', 'cannot',
    'hasnt', 'havent', 'hadnt', 'mustnt',
    'im', 'ive', 'ill', 'youre', 'youve', 'youd', 'youll',
    'hes', 'shes', 'weve', 'theyre', 'theyve', 'theyd', 'theyll',
    'whats', 'whos', 'thats', 'theres', 'heres', 'lets',
    // Adverbs & degree words
    'also', 'always', 'ever', 'here', 'there', 'how', 'just',
    'never', 'now', 'often', 'only', 'quite', 'really',
    'still', 'then', 'too', 'very', 'well', 'already',
    'almost', 'even', 'much', 'rather', 'again', 'perhaps',
    'anyway', 'anymore', 'elsewhere', 'everywhere', 'somehow', 'why',
    // Determiners & quantifiers
    'all', 'another', 'any', 'each', 'every', 'few', 'many',
    'more', 'most', 'no', 'none', 'not', 'other', 'others',
    'own', 'same', 'several', 'some', 'such', 'enough',
    // Query-intent verbs (meta-language, not what users seek)
    'find', 'finding', 'found', 'need', 'needs', 'needed', 'needing',
    'want', 'wants', 'wanted', 'wanting', 'look', 'looking', 'looked', 'looks',
    'search', 'searching', 'searched', 'show', 'showing', 'shown', 'shows',
    'tell', 'telling', 'told', 'tells', 'give', 'giving', 'gave', 'given', 'gives',
    'help', 'helping', 'helped', 'helps', 'know', 'knowing', 'knew', 'known', 'knows',
    'see', 'seeing', 'saw', 'seen', 'sees', 'try', 'trying', 'tried', 'tries',
    'ask', 'asking', 'asked', 'asks', 'think', 'thinking', 'thought', 'thinks',
    'seem', 'seems', 'seemed', 'seeming', 'say', 'saying', 'said', 'says',
    // Common filler & function words
    'able', 'ago', 'away', 'back', 'else', 'far', 'got', 'gonna', 'gotta',
    'hence', 'hereby', 'herein', 'instead', 'merely', 'please', 'regarding',
    'therefore', 'thus', 'via', 'vs', 'whereas', 'whereby', 'wherein',
    'whatever', 'whichever', 'whoever', 'yes', 'ok', 'okay',
  ]);

  // Extract meaningful search terms from a query (filter stopwords).
  // "who is Loreen Babcock" → ["loreen", "babcock"]
  // If everything is filtered, fall back to words longer than 2 chars.
  function extractSearchTerms(query) {
    const words = query.toLowerCase().split(/\s+/).filter(w => w.length > 0);
    const meaningful = words
      .map(w => w.replace(/[^\w]/g, ''))
      .filter(w => !STOPWORDS.has(w) && w.length > 1);
    if (meaningful.length === 0) {
      return words.filter(w => w.length > 2);
    }
    return meaningful;
  }

  // ==========================================================================
  // SEARCH ENGINE
  // ==========================================================================
  let pagefind = null;
  let allScoredResults = [];
  let displayedCount = 0;
  let activeFilters = new Set();
  let conversationMessages = [];
  let followUpCount = 0;
  let abortController = null;
  let filterCounts = {};
  let currentQuery = "";
  let allHighlightTerms = [];
  let lastExpandedTerms = null;
  let searchVersion = 0;
  let usedOrFallback = false;

  // --- DOM references (set during init) ---
  let els = {};

  // How long Pagefind may take to start before the page gives up on it, in
  // milliseconds. This catches a hung init (pagefind.js loaded but its entry
  // file or WASM failed, and the runtime waits forever). A load slower than that also ends in the server results.
  const PAGEFIND_INIT_TIMEOUT_MS = 8000;

  async function loadPagefind() {
    const pagefindPath = (global.scolta && global.scolta.pagefindPath) || '/pagefind/pagefind.js';
    pagefind = await import(pagefindPath);
    await pagefind.init();
    // Warm the index: triggers WASM compilation + fragment download.
    await pagefind.search("");
    console.log("[scolta] Pagefind index preloaded");
  }

  // Initialize Pagefind and preload the WASM index; rejects after
  // PAGEFIND_INIT_TIMEOUT_MS so a hung init cannot leave the page waiting.
  function initPagefind() {
    let timer;
    const timeout = new Promise(function (_, reject) {
      timer = setTimeout(function () {
        reject(new Error('Pagefind did not start within ' + PAGEFIND_INIT_TIMEOUT_MS + ' ms'));
      }, PAGEFIND_INIT_TIMEOUT_MS);
    });
    return Promise.race([loadPagefind(), timeout]).finally(function () {
      clearTimeout(timer);
    });
  }

  // --- Scoring functions (preserved exactly from original) ---

  function recencyScore(dateStr) {
    const CONFIG = getConfig();
    if (!dateStr) return 0;
    try {
      const contentDate = new Date(dateStr);
      if (isNaN(contentDate.getTime())) return 0;
      const now = new Date();
      const ageDays = (now - contentDate) / (1000 * 60 * 60 * 24);

      if (ageDays < CONFIG.RECENCY_PENALTY_AFTER_DAYS) {
        // Exponential decay boost for newer content
        return CONFIG.RECENCY_BOOST_MAX *
          Math.exp(-ageDays / CONFIG.RECENCY_HALF_LIFE_DAYS * Math.LN2);
      }
      // Penalty for very old content
      const yearsOver = (ageDays - CONFIG.RECENCY_PENALTY_AFTER_DAYS) / 365;
      return -Math.min(CONFIG.RECENCY_MAX_PENALTY, yearsOver * 0.05);
    } catch { return 0; }
  }

  function titleMatchScore(title, query) {
    const CONFIG = getConfig();
    if (!title || !query) return 0;
    const titleLower = title.toLowerCase();
    const terms = query.toLowerCase().split(/\s+/).filter(t => t.length > 2);
    if (terms.length === 0) return 0;

    let matchCount = 0;
    for (const term of terms) {
      // Full-word boundary match (both sides) — "skin" must not boost "Skinner"
      const regex = new RegExp(`\\b${term.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}\\b`, "i");
      if (regex.test(titleLower)) matchCount++;
    }

    if (matchCount === 0) return 0;
    let boost = CONFIG.TITLE_MATCH_BOOST;
    // Bonus when ALL search terms appear in title
    if (matchCount === terms.length && terms.length > 1) {
      boost *= CONFIG.TITLE_ALL_TERMS_MULTIPLIER;
    }
    return boost * (matchCount / terms.length);
  }

  function contentMatchScore(excerpt, query) {
    const CONFIG = getConfig();
    if (!excerpt || !query) return 0;
    const terms = query.toLowerCase().split(/\s+/).filter(t => t.length > 2);
    if (terms.length === 0) return 0;
    const excerptLower = excerpt.toLowerCase();

    let matchCount = 0;
    for (const term of terms) {
      const regex = new RegExp(`\\b${term.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}\\b`, "i");
      if (regex.test(excerptLower)) matchCount++;
    }
    if (matchCount === 0) return 0;
    return CONFIG.CONTENT_MATCH_BOOST * (matchCount / terms.length);
  }

  // --- AI features ---

  // The server answers a refused or switched off stage to a browser fetch as
  // 200 with `degraded`, the shape the canonical Scolta bundle reads. This
  // script keeps its own handling of the failures that status codes used to
  // carry: a spent budget (429) is "limit reached", everything else a failure.
  function degradedStatus(data) {
    return data && data.degraded_reason === "rate_limited" ? 429 : 503;
  }

  async function expandQuery(query) {
    const CONFIG = getConfig();
    const endpoints = getEndpoints();
    if (!CONFIG.AI_EXPAND_QUERY) return null;
    try {
      const resp = await fetch(endpoints.expand, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ query }),
        signal: abortController?.signal,
      });
      console.log("[scolta:expand] status:", resp.status);
      if (!resp.ok) {
        const errText = await resp.text();
        console.warn("[scolta:expand] error response:", errText);
        return null;
      }
      const data = await resp.json();
      console.log("[scolta:expand] response:", data);
      // A degraded answer is the server saying the stage cannot answer (off,
      // refused, out of budget): no expansion, as a non 2xx answer used to mean.
      if (data?.degraded) return null;
      const terms = Array.isArray(data) ? data : (Array.isArray(data?.terms) ? data.terms : null);
      return terms;
    } catch (e) {
      if (e.name === 'AbortError') return null;
      console.warn("[scolta:expand] failed:", e);
      return null;
    }
  }

  function summaryRequest(query, results, expandedTerms) {
    const expanded = expandedTerms.length
      ? `${query} (also searched: ${expandedTerms.join(', ')})`
      : query;
    // Keep a valid visitor query within the server's 1000 byte limit.
    const fits = new TextEncoder().encode(expanded).length <= 1000;
    return { query: fits ? expanded : query, results: toResultRefs(results) };
  }

  async function summarizeResults(query, results, expandedTerms = []) {
    const CONFIG = getConfig();
    const endpoints = getEndpoints();
    if (!CONFIG.AI_SUMMARIZE || results.length === 0) return null;
    const summaryEl = els.aiSummary;
    summaryEl.style.display = "block";
    summaryEl.className = "scolta-ai-summary loading";
    summaryEl.innerHTML = `
      <div class="scolta-ai-summary-label">
        <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M12 2L15.09 8.26 22 9.27 17 14.14 18.18 21.02 12 17.77 5.82 21.02 7 14.14 2 9.27 8.91 8.26 12 2z"/></svg>
        <span>${escapeHtml(tr('AI Overview'))}</span>
        <span class="scolta-ai-dots"><span>.</span><span>.</span><span>.</span></span>
      </div>
      <div class="scolta-ai-summary-text">
        <div class="scolta-ai-shimmer" style="width:95%"></div>
        <div class="scolta-ai-shimmer" style="width:88%"></div>
        <div class="scolta-ai-shimmer" style="width:72%"></div>
      </div>`;

    const topN = results.slice(0, CONFIG.AI_SUMMARY_TOP_N);
    const request = summaryRequest(query, topN, expandedTerms);

    try {
      const resp = await fetch(endpoints.summarize, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(request),
        signal: abortController?.signal,
      });
      if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
      const data = await resp.json();
      if (data.degraded) throw new Error(`HTTP ${degradedStatus(data)}`);
      if (data.summary) {
        summaryEl.className = "scolta-ai-summary";
        const formatted = formatSummary(data.summary);

        // The server builds its own context from `results` on every call; the
        // conversation this script keeps is the query and the answer only, no
        // client-built excerpt text (see `toResultRefs`).
        conversationMessages = [
          { role: 'user', content: request.query },
          { role: 'assistant', content: data.summary },
        ];

        const disclaimer = getDisclaimer();
        const disclaimerHtml = disclaimer
          ? `<div class="scolta-ai-summary-disclaimer">${escapeHtml(disclaimer)}</div>`
          : '';

        summaryEl.innerHTML = `
          <div class="scolta-ai-summary-label">
            <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M12 2L15.09 8.26 22 9.27 17 14.14 18.18 21.02 12 17.77 5.82 21.02 7 14.14 2 9.27 8.91 8.26 12 2z"/></svg>
            <span>${escapeHtml(tr('AI Overview'))}</span>
          </div>
          <div class="scolta-ai-summary-text">${formatted}</div>
          <div id="scolta-followup-thread" class="scolta-ai-followup-thread" style="display:none;"></div>
          ${CONFIG.AI_MAX_FOLLOWUPS > 0 ? `<div class="scolta-ai-followup-input" id="scolta-followup-input">
            <input type="text" id="scolta-followup-field" placeholder="${escapeHtml(tr('Ask a follow-up question...'))}"
                   data-scolta-followup-input>
            <button id="scolta-followup-btn" data-scolta-followup-submit>${escapeHtml(tr('Ask'))}</button>
            <span class="scolta-ai-followup-counter" id="scolta-followup-counter">${escapeHtml(remainingText(CONFIG.AI_MAX_FOLLOWUPS))}</span>
          </div>` : ''}
          ${disclaimerHtml}`;
      } else {
        summaryEl.style.display = "none";
      }
    } catch (e) {
      if (e.name === 'AbortError') return;
      console.warn("[scolta:summarize] failed:", e);
      summaryEl.className = "scolta-ai-summary error";
      summaryEl.innerHTML = `<div class="scolta-ai-summary-label">
          <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M12 2L15.09 8.26 22 9.27 17 14.14 18.18 21.02 12 17.77 5.82 21.02 7 14.14 2 9.27 8.91 8.26 12 2z"/></svg>
          <span>${escapeHtml(tr('AI Overview'))}</span>
        </div>
        <div class="scolta-ai-summary-text">${escapeHtml(tr('Summary unavailable. Results shown below.'))}</div>`;
    }
  }

  // --- Text and HTML: one rule (B160) ---
  //
  // Pagefind hands back HTML, not text: its `excerpt` (and `content`) is the
  // page text with `<`, `>`, `&` and quotes already escaped, and `<mark>`
  // around the matches. Every value from Pagefind is turned into plain text
  // with htmlToText first; everything this file writes into the page is
  // escaped exactly once, at the moment it is written, by escapeHtml or
  // highlightText. Escaping Pagefind's excerpt again, as this file used to,
  // showed a visitor "Tom &amp; Jerry".

  // Escape text for an element's content or a quoted attribute value. Pure
  // string replacement: no DOM, and quotes are escaped too, so the result is
  // safe inside `"..."`.
  function escapeHtml(text) {
    return String(text)
      .replace(/&/g, "&amp;")
      .replace(/</g, "&lt;")
      .replace(/>/g, "&gt;")
      .replace(/"/g, "&quot;")
      .replace(/'/g, "&#39;");
  }

  const NAMED_ENTITIES = { amp: "&", lt: "<", gt: ">", quot: "\"", apos: "'", nbsp: " " };

  // Turn an HTML fragment into the text a reader sees: tags removed, character
  // references decoded once. A `<` that does not open a tag is text, and an
  // unknown named reference is left as written.
  function htmlToText(html) {
    if (!html) return "";
    return String(html)
      .replace(/<\/?[A-Za-z][^<>]*>/g, "")
      .replace(/&(#[0-9]+|#[xX][0-9A-Fa-f]+|[A-Za-z]+);/g, function (whole, ref) {
        if (ref.charAt(0) === "#") {
          const hex = ref.charAt(1) === "x" || ref.charAt(1) === "X";
          const code = parseInt(ref.substring(hex ? 2 : 1), hex ? 16 : 10);
          if (!Number.isFinite(code) || code < 1 || code > 0x10ffff) return whole;
          try { return String.fromCodePoint(code); } catch (e) { return whole; }
        }
        const named = NAMED_ENTITIES[ref.toLowerCase()];
        return named === undefined ? whole : named;
      });
  }

  // Convert machine_name type to display label: "conference" → "Conference"
  function formatTypeName(t) {
    return t.replace(/_/g, " ").replace(/\b\w/g, function (c) { return c.toUpperCase(); });
  }

  // What the server actually needs to build its own context: the result
  // URLs, nothing else. The server resolves each one to the item it names,
  // checks the viewer may see it, and reads the item's own text; none of the
  // content or excerpt this script has locally travels to the endpoint.
  function toResultRefs(results) {
    return results
      .map(r => r.data.meta?.url || r.data.url || "")
      .filter(url => url)
      .map(url => ({ url }));
  }

  // Convert lightweight markdown from Claude's summary into safe HTML.
  function formatSummary(text) {
    const escaped = escapeHtml(text);
    const lines = escaped.split('\n');
    let html = '';
    let inList = false;

    for (const line of lines) {
      const trimmed = line.trim();
      if (trimmed === '') {
        if (inList) { html += '</ul>'; inList = false; }
        continue;
      }
      if (trimmed.startsWith('- ')) {
        if (!inList) { html += '<ul>'; inList = true; }
        html += `<li>${formatInline(trimmed.substring(2))}</li>`;
      } else {
        if (inList) { html += '</ul>'; inList = false; }
        html += `<p>${formatInline(trimmed)}</p>`;
      }
    }
    if (inList) html += '</ul>';
    return html;
  }

  // A fixed placeholder origin used only to ask the WHATWG URL parser how it
  // would resolve a same-site-looking path, without needing a real
  // window.location (this file also runs under plain Node for its tests).
  const SAME_SITE_PROBE_ORIGIN = 'https://scolta-same-site.invalid';

  // Apply inline formatting: **bold** and [text](url) links.
  //
  // A link renders only when its URL is `http:`/`https:` (parsed with `new
  // URL`, so `javascript:`, `data:` and the like never reach an `href`) or a
  // same-site path. "Same-site path" is decided by resolving the URL against
  // a fixed placeholder origin with `new URL` and checking the result is
  // still on that origin: a plain string check such as "starts with one `/`,
  // not two" is not enough, because browsers treat a backslash the same as a
  // forward slash for http(s) URLs, so `/\evil.example` or a stray control
  // character before a second slash (`/\t/evil.example`) resolves to another
  // origin exactly like `//evil.example` does, even though neither literally
  // starts with `//`. Anything that is not http(s) or same-site renders as
  // plain text: AI output can be steered by what it reads, and a planted
  // `[click here](javascript:...)` or `[click here](/\evil.example)` must not
  // become a clickable link off this site.
  // An `http:`/`https:` link is further checked against allowedLinkDomains
  // (empty list = allow all); a same-site path has no domain to check.
  function formatInline(text) {
    const allowedDomains = getAllowedLinkDomains();
    return text
      .replace(/\*\*(.+?)\*\*/g, '<strong>$1</strong>')
      .replace(/\[([^\]]+)\]\(([^)]+)\)/g, (match, linkText, url) => {
        let absolute;
        try {
          absolute = new URL(url);
        } catch {
          absolute = null;
        }
        if (!absolute) {
          // Require a single leading `/` on the literal text first (so
          // "evil.example" or "//evil.example" never reach the parser as a
          // path at all), then confirm with the parser that resolving it
          // against the placeholder origin really stays on that origin: a
          // literal check alone would still accept a backslash or control
          // character right after the slash that a browser's URL parser
          // treats as a second slash.
          if (!url.startsWith('/') || url.startsWith('//')) {
            return linkText;
          }
          let sameSite;
          try {
            sameSite = new URL(url, SAME_SITE_PROBE_ORIGIN);
          } catch {
            return linkText;
          }
          if (sameSite.origin !== SAME_SITE_PROBE_ORIGIN) {
            return linkText;
          }
          const path = sameSite.pathname + sameSite.search + sameSite.hash;
          // Dot segments can normalize `/a/..//evil.example` to a path
          // that starts with `//`, which a browser reads as a host.
          if (path.startsWith('//')) {
            return linkText;
          }
          return `<a href="${path}" target="_blank" rel="noopener">${linkText}</a>`;
        }
        if (absolute.protocol !== 'http:' && absolute.protocol !== 'https:') {
          return linkText;
        }
        if (allowedDomains.length === 0) {
          return `<a href="${url}" target="_blank" rel="noopener">${linkText}</a>`;
        }
        const host = absolute.hostname.replace(/^www\./, '');
        if (allowedDomains.some(d => host === d || host.endsWith('.' + d))) {
          return `<a href="${url}" target="_blank" rel="noopener">${linkText}</a>`;
        }
        // Non-allowed URL: show text only, no link.
        return linkText;
      });
  }

  // --- Follow-up conversation ---

  // Result URLs for a follow-up question, not text: the server resolves and
  // reads each one itself (see toResultRefs).
  async function searchForFollowUpContext(question) {
    if (!pagefind) return [];
    const terms = extractSearchTerms(question);
    const searchQuery = terms.length > 0 ? terms.join(' ') : question;
    try {
      const { toLoad, loaded } = await withIndexReload(async () => {
        const search = await pagefindSearch(searchQuery, new Set());
        const toLoad = Math.min(search.results.length, 20);
        const loaded = await Promise.all(
          search.results.slice(0, toLoad).map(r => r.data())
        );
        return { toLoad, loaded };
      });
      if (toLoad === 0) return [];
      const scored = scoreResults(loaded, searchQuery, 1.0);
      scored.sort((a, b) => b.score - a.score);
      const best = scored.slice(0, 5);
      const refs = toResultRefs(best);
      console.log(`[scolta:followup] Found ${refs.length} additional results for: ${searchQuery} (from ${toLoad} candidates)`);
      return refs;
    } catch (e) {
      console.warn("[scolta:followup] context search failed:", e);
      return [];
    }
  }

  function updateFollowUpCounter(remaining) {
    const CONFIG = getConfig();
    const counter = document.getElementById("scolta-followup-counter");
    if (counter) counter.textContent = remainingText(remaining);

    if (remaining <= 0) {
      followUpCount = CONFIG.AI_MAX_FOLLOWUPS;
      const inputEl = document.getElementById("scolta-followup-input");
      if (inputEl) {
        inputEl.innerHTML = '<span class="scolta-ai-followup-counter" style="width:100%;text-align:center;">' + escapeHtml(tr('Follow-up limit reached. Start a new search to ask more questions.')) + '</span>';
      }
    }
  }

  async function submitFollowUp() {
    const CONFIG = getConfig();
    const endpoints = getEndpoints();
    const input = document.getElementById("scolta-followup-field");
    const btn = document.getElementById("scolta-followup-btn");
    const question = input.value.trim();
    if (!question || conversationMessages.length === 0) return;
    if (followUpCount >= CONFIG.AI_MAX_FOLLOWUPS) return;

    input.disabled = true;
    btn.disabled = true;
    input.value = '';

    // Capture the search version at the time the follow-up was initiated.
    // If a new search starts while this follow-up is in-flight, the response
    // is stale and must be discarded to prevent cross-query contamination.
    const followUpVersion = searchVersion;

    const threadEl = document.getElementById("scolta-followup-thread");
    threadEl.style.display = "block";
    const turnEl = document.createElement("div");
    turnEl.className = "scolta-ai-followup-turn";
    turnEl.innerHTML = `<div class="scolta-ai-followup-question">${escapeHtml(question)}</div>
      <div class="scolta-ai-followup-answer"><span class="scolta-ai-dots"><span>.</span><span>.</span><span>.</span></span></div>`;
    threadEl.appendChild(turnEl);
    turnEl.scrollIntoView({ behavior: 'smooth', block: 'nearest' });

    const extraResults = await searchForFollowUpContext(question);

    // Discard if a new search started while we were fetching context
    if (followUpVersion !== searchVersion) {
      console.log('[scolta:followup] Discarding stale follow-up (version', followUpVersion, 'vs current', searchVersion, ')');
      return;
    }

    conversationMessages.push({ role: 'user', content: question });

    try {
      const resp = await fetch(endpoints.followup, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ messages: conversationMessages, results: extraResults }),
        signal: abortController?.signal,
      });

      // Discard if a new search started while we were waiting for the response
      if (followUpVersion !== searchVersion) {
        console.log('[scolta:followup] Discarding stale follow-up response (version', followUpVersion, 'vs current', searchVersion, ')');
        conversationMessages.pop();
        return;
      }

      if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
      const data = await resp.json();
      if (data.degraded) throw new Error(`HTTP ${degradedStatus(data)}`);

      if (data.response) {
        conversationMessages.push({ role: 'assistant', content: data.response });
        turnEl.querySelector(".scolta-ai-followup-answer").innerHTML = formatSummary(data.response);
        const remaining = data.remaining ?? (CONFIG.AI_MAX_FOLLOWUPS - followUpCount - 1);
        followUpCount++;
        updateFollowUpCounter(remaining);
      } else {
        turnEl.querySelector(".scolta-ai-followup-answer").textContent = tr('No response available.');
      }
    } catch (e) {
      if (e.name === 'AbortError') {
        // Search was cancelled — follow-up is stale, clean up silently
        conversationMessages.pop();
        return;
      }
      console.warn("[scolta:followup] failed:", e);
      if (e.message && e.message.includes('429')) {
        turnEl.querySelector(".scolta-ai-followup-answer").textContent = tr('Follow-up limit reached.');
        updateFollowUpCounter(0);
      } else {
        turnEl.querySelector(".scolta-ai-followup-answer").textContent = tr('Follow-up unavailable. Please try again.');
        conversationMessages.pop();
      }
    }

    if (followUpCount < CONFIG.AI_MAX_FOLLOWUPS) {
      input.disabled = false;
      btn.disabled = false;
      input.focus();
    }
  }

  function renderExpandedTerms(terms, originalQuery) {
    const container = els.expandedTerms;
    if (!terms || terms.length === 0) {
      container.style.display = "none";
      return;
    }
    const filtered = terms.filter(t => t.toLowerCase() !== originalQuery.toLowerCase());
    if (filtered.length === 0) {
      container.style.display = "none";
      return;
    }
    container.style.display = "flex";
    container.innerHTML = '<span style="font-size:0.8rem;color:#666;margin-right:0.2rem;">' + escapeHtml(tr('Also try:')) + '</span>' +
      filtered
        .map(t => `<span class="scolta-expanded-term" data-scolta-search-term="${escapeHtml(t)}">${escapeHtml(t)}</span>`)
        .join("");
  }

  function searchTerm(term) {
    els.queryInput.value = term;
    doSearch();
  }

  // --- Pagefind search helper ---

  // The index is updated in place (B218): each update publishes new content
  // addressed files and a new `pagefind-entry.json`, and keeps the files it
  // replaced for 24 hours. A tab that loaded the index longer ago than that
  // can ask for a chunk or fragment that is gone, and Pagefind throws (the
  // 404 body does not decompress). Reload the index once, which fetches the
  // current entry and meta, and run the search again. Concurrent failures
  // share one reload.
  let reloading = null;

  function reloadIndex() {
    if (!reloading) {
      reloading = (async () => {
        try {
          await pagefind.destroy();
        } catch (e) {
          // Nothing loaded to destroy.
        }
        await pagefind.init();
      })().finally(() => {
        reloading = null;
      });
    }
    return reloading;
  }

  async function withIndexReload(run) {
    try {
      return await run();
    } catch (err) {
      if (!pagefind) throw err;
      console.warn("[scolta] search failed; reloading the index once", err);
      await reloadIndex();
      return run();
    }
  }

  async function pagefindSearch(query, filters) {
    const searchOpts = {};
    if (filters && filters.size > 0) {
      const arr = [...filters];
      searchOpts.filters = {
        site: arr.length === 1 ? arr[0] : arr
      };
    }
    return pagefind.search(query, searchOpts);
  }

  // Lowercase, trimmed, whitespace collapsed: the form the server normalizes
  // queries to as well.
  function normalizeQuery(text) {
    return (text || '').trim().replace(/\s+/g, ' ').toLowerCase();
  }

  function trimSlash(path) {
    return path.length > 1 ? path.replace(/\/+$/, '') : path;
  }

  // The paths promoted by the user's query: every configured priority page
  // whose keyword the normalized query contains as a whole word or phrase.
  function promotedPaths(query) {
    const CONFIG = getConfig();
    const normalized = normalizeQuery(query);
    const paths = new Set();
    if (!normalized) return paths;
    for (const page of CONFIG.PRIORITY_PAGES.pages || []) {
      const keyword = normalizeQuery(page.keyword);
      if (!keyword) continue;
      const escaped = keyword.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
      const whole = new RegExp(`(?:^|[^\\p{L}\\p{N}])${escaped}(?:[^\\p{L}\\p{N}]|$)`, 'u');
      if (whole.test(normalized)) paths.add(trimSlash(page.path));
    }
    return paths;
  }

  // Score a set of loaded results against a query.
  //
  // The sum of the Pagefind position, recency, title and excerpt signals,
  // times the source weight, times the result's type boost, times the
  // priority boost when the user's query promotes its path.
  function scoreResults(loaded, query, sourceWeight) {
    const CONFIG = getConfig();
    const count = loaded.length;
    const promoted = promotedPaths(currentQuery || query);
    return loaded.map((data, i) => {
      const pagefindScore = count > 1 ? 1 - (i / (count - 1)) : 1;
      const recency = recencyScore(data.meta?.date);
      const titleBoost = titleMatchScore(data.meta?.title, query);
      const contentBoost = contentMatchScore(data.excerpt, query);
      const typeBoost = CONFIG.TYPE_BOOSTS[data.meta?.type] ?? 1;
      const url = trimSlash(data.meta?.url || data.url || '');
      const priorityBoost = promoted.has(url) ? CONFIG.PRIORITY_PAGES.boost : 1;
      const finalScore = (pagefindScore + recency + titleBoost + contentBoost)
        * sourceWeight * typeBoost * priorityBoost;
      return { data, score: finalScore };
    });
  }

  // Compute facet counts from actual result set.
  function computeFilterCounts(results) {
    const counts = {};
    for (const r of results) {
      const site = r.data.meta?.site;
      if (site) {
        counts[site] = (counts[site] || 0) + 1;
      }
    }
    return counts;
  }

  // Deduplicate results with near-identical titles using Jaccard similarity.
  // Run AFTER sorting — keeps the higher-scored result for each cluster.
  function deduplicateByTitle(results) {
    const kept = [];
    const seenTitles = [];

    for (const r of results) {
      const title = (r.data.meta?.title || '').toLowerCase();
      const base = title.split('|')[0].trim();
      const words = new Set(base.replace(/[^\w\s]/g, '').split(/\s+/).filter(w => w.length > 2));

      if (words.size === 0) {
        kept.push(r);
        continue;
      }

      // Check against all kept titles for high overlap (Jaccard >= 0.7)
      let isDuplicate = false;
      for (const seen of seenTitles) {
        const intersection = [...words].filter(w => seen.words.has(w)).length;
        const union = new Set([...words, ...seen.words]).size;
        if (union > 0 && intersection / union >= 0.7) {
          isDuplicate = true;
          break;
        }
      }

      if (!isDuplicate) {
        seenTitles.push({ words });
        kept.push(r);
      }
    }

    if (kept.length < results.length) {
      console.log(`[scolta:dedup] Removed ${results.length - kept.length} near-duplicate titles`);
    }
    return kept;
  }

  // Merge scored results, keeping highest score per URL.
  function mergeResults(currentResults, newResults) {
    const urlMap = new Map();
    for (const r of currentResults) {
      const url = r.data.meta?.url || r.data.url || '';
      const prev = urlMap.get(url);
      if (!prev || r.score > prev.score) {
        urlMap.set(url, r);
      }
    }
    for (const r of newResults) {
      const url = r.data.meta?.url || r.data.url || '';
      const prev = urlMap.get(url);
      if (!prev || r.score > prev.score) {
        urlMap.set(url, r);
      }
    }
    return [...urlMap.values()];
  }

  // ==========================================================================
  // SHARED SEARCH HELPERS
  // ==========================================================================

  async function loadAndScoreSearch(search, query, weight) {
    const CONFIG = getConfig();
    const toLoad = Math.min(search.results.length, CONFIG.MAX_PAGEFIND_RESULTS);
    if (toLoad === 0) return [];
    const loaded = await Promise.all(
      search.results.slice(0, toLoad).map(r => r.data())
    );
    return scoreResults(loaded, query, weight);
  }

  async function searchAndLoadParallel(queries, filters, originalQuery) {
    const CONFIG = getConfig();
    if (queries.length === 0) return [];

    const searches = await Promise.all(
      queries.map(q => pagefindSearch(q.term, filters))
    );

    const loadPromises = [];
    for (let i = 0; i < searches.length; i++) {
      const search = searches[i];
      const { term, weight } = queries[i];
      const toLoad = Math.min(search.results.length, CONFIG.MAX_PAGEFIND_RESULTS);
      for (let j = 0; j < toLoad; j++) {
        loadPromises.push(
          search.results[j].data().then(data => ({ data, term, weight }))
        );
      }
    }
    const allLoaded = await Promise.all(loadPromises);

    const byTerm = new Map();
    for (const item of allLoaded) {
      if (!byTerm.has(item.term)) byTerm.set(item.term, []);
      byTerm.get(item.term).push(item);
    }

    let results = [];
    for (const [term, items] of byTerm) {
      const weight = items[0].weight;
      const loaded = items.map(i => i.data);
      const scoredVsTerm = scoreResults(loaded, term, weight);
      const scoredVsOriginal = scoreResults(loaded, originalQuery, weight * 0.5);

      const best = scoredVsTerm.map((r, idx) => ({
        data: r.data,
        score: Math.max(r.score, scoredVsOriginal[idx].score),
      }));
      results = mergeResults(results, best);
    }

    return results;
  }

  async function mergeExpandedSearchResults(expandedTerms, originalQuery, searchQuery, preserveFilters, version) {
    const CONFIG = getConfig();
    if (!expandedTerms || expandedTerms.length === 0) return;

    const validTerms = expandedTerms.filter(
      t => t.toLowerCase() !== originalQuery.toLowerCase()
    );
    if (validTerms.length === 0) return;

    if (version !== searchVersion) {
      console.log('[scolta:expand] Discarding stale expansion (version', version, 'vs current', searchVersion, ')');
      return;
    }

    for (const term of validTerms) {
      for (const word of term.toLowerCase().split(/\s+/)) {
        if (word.length > 2 && !allHighlightTerms.includes(word)) {
          allHighlightTerms.push(word);
        }
      }
    }

    const queries = [];
    let weightIndex = 0;
    for (const term of validTerms) {
      const weight = Math.max(CONFIG.EXPAND_PRIMARY_WEIGHT - (weightIndex * 0.05), 0.4);
      queries.push({ term, weight });
      weightIndex++;

      const words = extractSearchTerms(term);
      if (words.length > 1) {
        for (const word of words) {
          if (word.length > 2 && !queries.some(q => q.term === word)) {
            const wordWeight = Math.max(CONFIG.EXPAND_PRIMARY_WEIGHT - (weightIndex * 0.05), 0.4);
            queries.push({ term: word, weight: wordWeight });
            weightIndex++;
          }
        }
      }
    }

    const expandedResults = renderableResults(await searchAndLoadParallel(queries, activeFilters, searchQuery));

    if (version !== searchVersion) {
      console.log('[scolta:expand] Discarding stale expansion after load (version', version, 'vs current', searchVersion, ')');
      return;
    }

    allScoredResults = mergeResults(allScoredResults, expandedResults);
    allScoredResults.sort((a, b) => b.score - a.score);
    allScoredResults = deduplicateByTitle(allScoredResults);
    displayedCount = 0;

    if (!preserveFilters) {
      filterCounts = computeFilterCounts(allScoredResults);
      renderFilters();
    }

    renderResults(true);
    console.log(`[scolta:expand] Merged ${allScoredResults.length} results from primary + ${validTerms.length} expanded terms`);
  }

  // --- Main search ---

  // Count one search for the site's search report. Sent once per search the
  // visitor runs, after its results render, with the query and the number of
  // results and nothing else: no cookie is read, nothing is retried. Off when
  // the settings switch analytics off (`analytics` in the rendered config).
  function logSearch(query, results) {
    if (!(global.scolta && global.scolta.analytics) || !navigator.sendBeacon) return;
    const body = new Blob([JSON.stringify({ query, results })], { type: 'application/json' });
    navigator.sendBeacon('/api/v1/search/log', body);
  }

  // `preserveFilters` is true for a filter toggle, which is not a new search.
  // `fromUrl` is true for the search the page runs from its `?q=` parameter:
  // the server already counted that one when it rendered the page.
  async function doSearch(preserveFilters, fromUrl) {
    preserveFilters = preserveFilters || false;
    const CONFIG = getConfig();
    const query = els.queryInput.value.trim();
    if (!query || !pagefind) return;

    const version = ++searchVersion;

    if (abortController) abortController.abort();
    abortController = new AbortController();

    currentQuery = query;
    displayedCount = 0;
    allScoredResults = [];
    conversationMessages = [];
    followUpCount = 0;
    if (!preserveFilters) {
      activeFilters.clear();
    }

    els.layout.style.display = "grid";
    els.results.innerHTML = '<p class="scolta-searching">' + escapeHtml(tr('Searching...')) + '</p>';
    els.resultsHeader.innerHTML = "";
    els.noResults.style.display = "none";
    els.aiSummary.style.display = "none";
    els.loadMore.style.display = "none";
    if (!preserveFilters) {
      els.expandedTerms.style.display = "none";
    }

    const meaningfulTerms = extractSearchTerms(query);
    const searchQuery = meaningfulTerms.length > 0 ? meaningfulTerms.join(' ') : query;
    console.log('[scolta:search] Filtered query:', JSON.stringify(searchQuery), '(original:', JSON.stringify(query), ')');

    allHighlightTerms = meaningfulTerms.length > 0
      ? meaningfulTerms.filter(t => t.length > 2)
      : query.toLowerCase().split(/\s+/).filter(t => t.length > 2);
    // A query of only short words ("go") keeps those words as its terms, so
    // the false positive check has something to look for.
    if (allHighlightTerms.length === 0) {
      allHighlightTerms = (meaningfulTerms.length > 0 ? meaningfulTerms : query.toLowerCase().split(/\s+/))
        .filter(t => t.length > 0);
    }

    // Phase 1: Primary search — render results IMMEDIATELY
    const expandPromise = preserveFilters
      ? Promise.resolve(lastExpandedTerms)
      : expandQuery(query);

    await withIndexReload(async () => {
      const search = await pagefindSearch(searchQuery, activeFilters);
      allScoredResults = renderableResults(await loadAndScoreSearch(search, searchQuery, 1.0));
      return search;
    });

    // OR fallback: only activate when AND search returns ZERO results.
    // This prevents diluting precision when the user provides many terms
    // to find a specific piece of content. When it activates, we set a flag
    // so the UI can inform the user that the search was broadened.
    usedOrFallback = false;
    // A primary search whose every hit is a false positive found nothing.
    if (meaningfulTerms.length > 1 && allScoredResults.length === 0) {
      console.log('[scolta:search] AND returned 0 results — running OR fallback');
      const orQueries = meaningfulTerms.map(term => ({ term, weight: 0.6 }));
      const orResults = renderableResults(await searchAndLoadParallel(orQueries, activeFilters, searchQuery));
      allScoredResults = mergeResults(allScoredResults, orResults);
      usedOrFallback = allScoredResults.length > 0;
    }

    allScoredResults.sort((a, b) => b.score - a.score);
    allScoredResults = deduplicateByTitle(allScoredResults);

    if (!preserveFilters) {
      filterCounts = computeFilterCounts(allScoredResults);
    }

    renderFilters();
    renderResults();

    if (!preserveFilters && !fromUrl && version === searchVersion) {
      logSearch(query, allScoredResults.length);
    }

    // Phase 2: Expanded searches — asynchronous merge
    expandPromise.then(expandedTerms => {
      if (!preserveFilters) {
        lastExpandedTerms = expandedTerms;
      }
      renderExpandedTerms(expandedTerms, query);
      mergeExpandedSearchResults(expandedTerms, query, searchQuery, preserveFilters, version);
    });

    // Phase 3: AI summarization
    const earlyExpandedTerms = lastExpandedTerms && !preserveFilters
      ? null
      : lastExpandedTerms;
    const expandedLabel = earlyExpandedTerms
      ? earlyExpandedTerms.filter(t => t.toLowerCase() !== query.toLowerCase())
      : [];
    summarizeResults(query, allScoredResults, expandedLabel);
  }

  function clearSearch() {
    if (abortController) abortController.abort();
    abortController = null;
    els.queryInput.value = '';
    els.searchClear.style.display = "none";
    els.layout.style.display = "none";
    els.expandedTerms.style.display = "none";
    els.aiSummary.style.display = "none";
    els.noResults.style.display = "none";
    allScoredResults = [];
    displayedCount = 0;
    conversationMessages = [];
    followUpCount = 0;
    activeFilters.clear();
    window.scrollTo({ top: 0, behavior: 'smooth' });
    els.queryInput.focus();
  }

  // --- Filter handling ---

  function renderFilters() {
    const container = els.filters;
    const entries = Object.entries(filterCounts).sort((a, b) => b[1] - a[1]);
    if (entries.length === 0) { container.innerHTML = ""; return; }

    let html = '<h3>' + escapeHtml(tr('Site')) + '</h3>';
    for (const [site, count] of entries) {
      const isActive = activeFilters.has(site);
      const checked = isActive ? "checked" : "";
      const activeClass = isActive ? " active" : "";
      html += `<label class="scolta-filter-item${activeClass}">
        <input type="checkbox" value="${escapeHtml(site)}" ${checked}
               data-scolta-filter="${escapeHtml(site)}">
        ${escapeHtml(site)} <span class="scolta-filter-count">(${count})</span>
      </label>`;
    }
    container.innerHTML = html;
  }

  async function toggleFilter(site) {
    if (activeFilters.has(site)) {
      activeFilters.delete(site);
    } else {
      activeFilters.add(site);
    }
    await doSearch(true);
  }

  // --- Result rendering ---

  // Plain text in, HTML out: the text escaped once, each highlight term
  // wrapped in <mark>. Matching runs on the text, never on escaped HTML, so a
  // term can neither match inside an entity nor smuggle markup in.
  function highlightText(text, terms) {
    if (!text) return "";
    terms = (terms || allHighlightTerms).filter(function (t) { return t && t.length > 0; });
    if (terms.length === 0) return escapeHtml(text);
    const pattern = terms
      .slice()
      .sort(function (a, b) { return b.length - a.length; })
      .map(function (t) { return t.replace(/[.*+?^${}()|[\]\\]/g, '\\$&'); })
      .join("|");
    const regex = new RegExp(`(${pattern})`, "gi");
    return String(text)
      .split(regex)
      .map(function (piece, i) {
        // split() with one capture group puts the matches at the odd indexes.
        return i % 2 === 1 ? `<mark>${escapeHtml(piece)}</mark>` : escapeHtml(piece);
      })
      .join("");
  }

  // Plain text, cut to maxLen at a word boundary where one is near.
  function truncateExcerpt(text, maxLen) {
    const clean = htmlToText(text);
    if (clean.length <= maxLen) return clean;
    const truncated = clean.substring(0, maxLen);
    const lastSpace = truncated.lastIndexOf(" ");
    return (lastSpace > maxLen * 0.8 ? truncated.substring(0, lastSpace) : truncated) + "…";
  }

  /**
   * Find the best excerpt to display for a result, as plain text.
   *
   * If the default excerpt contains a search/highlight term, use it.
   * Otherwise, scan the full content for a passage that contains a
   * matching term and extract a window around it. This ensures expanded-
   * term matches show WHY the result matched, not just the city name.
   *
   * Returns text, not HTML: the renderer escapes it once with highlightText.
   */
  function bestExcerpt(data, maxLen, terms) {
    terms = (terms || allHighlightTerms).filter(function (t) { return t && t.length > 0; });
    var raw = data.excerpt || "";

    // With no term to look for there is nothing to call a false positive.
    if (terms.length === 0) return truncateExcerpt(raw, maxLen);
    var clean = htmlToText(raw).toLowerCase();

    // Check if the default excerpt already contains a highlight term
    for (var i = 0; i < terms.length; i++) {
      if (clean.indexOf(terms[i].toLowerCase()) !== -1) {
        return truncateExcerpt(raw, maxLen);
      }
    }

    // Default excerpt has no matching terms — try full content
    var content = data.content || "";
    if (!content) return truncateExcerpt(raw, maxLen);

    var contentPlain = htmlToText(content);
    var contentClean = contentPlain.toLowerCase();
    var bestPos = -1;

    for (var j = 0; j < terms.length; j++) {
      var pos = contentClean.indexOf(terms[j].toLowerCase());
      if (pos !== -1 && (bestPos === -1 || pos < bestPos)) {
        bestPos = pos;
      }
    }

    if (bestPos === -1) {
      // No highlight term in excerpt or content. Check if the TITLE
      // contains a term — if so, show the excerpt as context.
      var titleClean = htmlToText(data.meta?.title || "").toLowerCase();
      for (var k = 0; k < terms.length; k++) {
        if (titleClean.indexOf(terms[k].toLowerCase()) !== -1) {
          return truncateExcerpt(raw, maxLen);
        }
      }
      // No match in title, excerpt, or content — this is a false
      // positive. Return null so the renderer can skip it.
      return null;
    }

    // Extract a window around the match
    var windowStart = Math.max(0, bestPos - 60);
    var windowEnd = Math.min(contentPlain.length, bestPos + maxLen - 60);

    // Align to word boundaries
    if (windowStart > 0) {
      var nextSpace = contentPlain.indexOf(" ", windowStart);
      if (nextSpace !== -1 && nextSpace < bestPos) windowStart = nextSpace + 1;
    }
    var lastSpace = contentPlain.lastIndexOf(" ", windowEnd);
    if (lastSpace > bestPos) windowEnd = lastSpace;

    var snippet = contentPlain.substring(windowStart, windowEnd);
    return (windowStart > 0 ? "…" : "") + snippet + (windowEnd < contentPlain.length ? "…" : "");
  }

  // The results that render, each with its excerpt: a result whose term is in
  // none of its excerpt, content or title (bestExcerpt's null) is dropped.
  //
  // Pagefind answers a term it has no indexed word for with the longest
  // indexed word the term starts with (pagefind_web `find_word_extensions`,
  // "checking the inverse"), so "kerneltrap" returns every page with "kernel"
  // on it. Every count, page and summary works from this list, never from the
  // raw hits (B170b), so the header never counts a card the page skips.
  function renderableResults(results) {
    const CONFIG = getConfig();
    const kept = [];
    for (const r of results) {
      const excerpt = bestExcerpt(r.data, CONFIG.EXCERPT_LENGTH);
      if (excerpt !== null) kept.push({ data: r.data, score: r.score, excerpt });
    }
    return kept;
  }

  function renderResults(isExpanded) {
    isExpanded = isExpanded || false;
    const CONFIG = getConfig();
    const container = els.results;
    const header = els.resultsHeader;
    const noResults = els.noResults;
    const loadMore = els.loadMore;

    // Filter before counting: the header, "Showing N" and "Show more" all
    // describe cards that render, and a page is RESULTS_PER_PAGE of them.
    const filtered = renderableResults(allScoredResults);

    if (filtered.length === 0) {
      container.innerHTML = "";
      header.innerHTML = "";
      noResults.style.display = "block";
      loadMore.style.display = "none";
      return;
    }

    noResults.style.display = "none";
    const showing = Math.min(displayedCount + CONFIG.RESULTS_PER_PAGE, filtered.length);
    const countArgs = {
      count: filtered.length.toLocaleString(),
      query: currentQuery,
      sites: [...activeFilters].join(', '),
    };
    let countLabel;
    if (activeFilters.size > 0) {
      countLabel = filtered.length === 1
        ? tr('{count} result for "{query}" in {sites}', countArgs)
        : tr('{count} results for "{query}" in {sites}', countArgs);
    } else {
      countLabel = filtered.length === 1
        ? tr('{count} result for "{query}"', countArgs)
        : tr('{count} results for "{query}"', countArgs);
    }
    const expandLabel = isExpanded ? ' ' + tr('(with expanded terms)') : '';
    const orFallbackLabel = usedOrFallback ? ' — ' + tr('no exact matches found, showing partial matches') : '';
    header.innerHTML = `<span>${escapeHtml(countLabel + expandLabel + orFallbackLabel)}</span>
                        <span>${escapeHtml(tr('Showing {count}', { count: showing }))}</span>`;

    let html = "";
    for (let i = displayedCount; i < showing; i++) {
      const { data, excerpt } = filtered[i];
      // Every value from Pagefind as plain text (see htmlToText).
      const meta = function (key) { return htmlToText(data.meta?.[key] || ""); };
      const title = meta("title") || tr('Untitled');
      const url = data.meta?.url || data.url || "#";
      const site = meta("site");
      const date = meta("date");
      const itemType = meta("type");
      const location = meta("location");
      const eventDates = meta("event_dates");
      const description = meta("description");
      const highlighted = excerpt !== description ? highlightText(excerpt) : "";

      const displayTitle = title.length > 90 ? title.substring(0, 87) + "\u2026" : title;

      // Build metadata chips. An index written by Trovato's
      // `search_result` lens names its own metadata, in its order, under
      // `lens` (keys) and `lens_<key>` (each one's text): those chips
      // replace the type badge and the date. Otherwise the type badge and
      // the date, as before.
      let metaHtml = "";
      const lensKeys = meta("lens").split(",").map(function (k) { return k.trim(); })
        .filter(function (k) { return /^[a-z][a-z0-9_]*$/.test(k); });
      if (lensKeys.length > 0) {
        for (const key of lensKeys) {
          const text = meta("lens_" + key);
          if (text) {
            metaHtml += `<span class="scolta-result-lens scolta-result-lens--${key}">${escapeHtml(text)}</span>`;
          }
        }
      } else if (itemType) {
        metaHtml += `<span class="scolta-type-badge">${escapeHtml(formatTypeName(itemType))}</span>`;
      } else if (site) {
        metaHtml += `<span class="scolta-site-badge">${escapeHtml(site)}</span>`;
      }
      if (location) {
        metaHtml += `<span class="scolta-result-location">${escapeHtml(location)}</span>`;
      }
      if (eventDates) {
        metaHtml += `<span class="scolta-result-event-dates">${escapeHtml(eventDates)}</span>`;
      } else if (date && lensKeys.length === 0) {
        metaHtml += `<span class="scolta-result-date">${escapeHtml(date)}</span>`;
      }

      // Show description if available, otherwise fall back to search excerpt
      let bodyHtml = "";
      if (description) {
        bodyHtml += `<div class="scolta-result-description">${highlightText(description)}</div>`;
      }
      if (highlighted) {
        bodyHtml += `<div class="scolta-result-excerpt">${highlighted}</div>`;
      }

      html += `<div class="scolta-result-card">
        <a class="scolta-result-title" href="${escapeHtml(url)}"
           title="${escapeHtml(title)}">${highlightText(displayTitle)}</a>
        <div class="scolta-result-meta">${metaHtml}</div>
        ${bodyHtml}
        <a class="scolta-result-url" href="${escapeHtml(url)}">${escapeHtml(url)}</a>
      </div>`;
    }

    if (displayedCount === 0) {
      container.innerHTML = html;
    } else {
      // Append without re-parsing existing DOM nodes (avoids tearing down
      // and rebuilding all existing result cards on "show more").
      container.insertAdjacentHTML('beforeend', html);
    }
    displayedCount = showing;

    loadMore.style.display = (showing < filtered.length) ? "block" : "none";
  }

  function showMore() {
    renderResults(lastExpandedTerms && lastExpandedTerms.length > 0);
  }

  // ==========================================================================
  // PUBLIC API
  // ==========================================================================

  function init(containerSelector) {
    const root = document.querySelector(containerSelector || '#scolta-search');
    if (!root) {
      console.error('[scolta] Container not found:', containerSelector);
      return;
    }

    // Build the search UI inside the container.
    root.innerHTML = `
      <div class="scolta-search-box">
        <div class="scolta-search-input-wrap">
          <input type="text" id="scolta-query" placeholder="${escapeHtml(tr('Search...'))}"
                 autofocus autocomplete="off">
          <button class="scolta-search-clear" id="scolta-search-clear"
                  style="display:none;" aria-label="${escapeHtml(tr('Clear search'))}">&times;</button>
        </div>
        <button class="scolta-search-btn" id="scolta-search-btn">${escapeHtml(tr('Search'))}</button>
      </div>

      <div id="scolta-expanded-terms" class="scolta-expanded-terms" style="display:none;"></div>

      <div class="scolta-layout" id="scolta-layout" style="display:none;">
        <aside class="scolta-filters" id="scolta-filters"></aside>
        <div>
          <div id="scolta-ai-summary" style="display:none;"></div>
          <div class="scolta-results-header" id="scolta-results-header"></div>
          <div id="scolta-results"></div>
          <button class="scolta-load-more" id="scolta-load-more" style="display:none;">${escapeHtml(tr('Show more results'))}</button>
        </div>
      </div>

      <div class="scolta-no-results" id="scolta-no-results" style="display:none;">
        <p style="font-size:1.2rem;">${escapeHtml(tr('No results found.'))}</p>
        <p style="margin-top:0.5rem;">${escapeHtml(tr('Try different keywords or clear your site filters.'))}</p>
      </div>
    `;

    // Cache DOM references.
    els = {
      queryInput: root.querySelector('#scolta-query'),
      searchClear: root.querySelector('#scolta-search-clear'),
      searchBtn: root.querySelector('#scolta-search-btn'),
      expandedTerms: root.querySelector('#scolta-expanded-terms'),
      layout: root.querySelector('#scolta-layout'),
      filters: root.querySelector('#scolta-filters'),
      aiSummary: root.querySelector('#scolta-ai-summary'),
      resultsHeader: root.querySelector('#scolta-results-header'),
      results: root.querySelector('#scolta-results'),
      loadMore: root.querySelector('#scolta-load-more'),
      noResults: root.querySelector('#scolta-no-results'),
    };

    // Event listeners.
    els.queryInput.addEventListener("keydown", (e) => {
      if (e.key === "Enter") doSearch();
    });

    els.queryInput.addEventListener("input", () => {
      els.searchClear.style.display = els.queryInput.value.length > 0 ? "block" : "none";
    });

    els.searchClear.addEventListener("click", clearSearch);
    els.searchBtn.addEventListener("click", () => doSearch());
    els.loadMore.addEventListener("click", showMore);

    // Event delegation for dynamically rendered elements.
    // This replaces inline onclick/onchange handlers with a single listener,
    // avoiding fragile string escaping and ensuring robust event handling
    // for all dynamically created UI elements.
    root.addEventListener("click", (e) => {
      // Expanded term click → search that term
      const termEl = e.target.closest("[data-scolta-search-term]");
      if (termEl) {
        searchTerm(termEl.dataset.scoltaSearchTerm);
        return;
      }
      // Follow-up submit button
      if (e.target.closest("[data-scolta-followup-submit]")) {
        submitFollowUp();
        return;
      }
    });

    root.addEventListener("change", (e) => {
      // Filter checkbox toggle
      const filterEl = e.target.closest("[data-scolta-filter]");
      if (filterEl) {
        toggleFilter(filterEl.dataset.scoltaFilter);
      }
    });

    root.addEventListener("keydown", (e) => {
      // Follow-up input Enter key
      if (e.key === "Enter" && e.target.closest("[data-scolta-followup-input]")) {
        submitFollowUp();
      }
    });

    // Init Pagefind. The interface stays hidden until the index has loaded.
    // The promise is init's answer: it rejects when Pagefind is unavailable or
    // hung, and search-init.js then sends the visitor to the server's results.
    root.hidden = true;
    const ready = initPagefind().then(function () {
      root.hidden = false;
    }, function (err) {
      console.warn("[scolta] Pagefind unavailable; falling back to the server results", err);
      pagefind = null;
      root.innerHTML = "";
      throw err;
    });

    // Auto-search from URL ?q= parameter.
    var params = new URLSearchParams(window.location.search);
    var urlQuery = params.get("q");
    if (urlQuery) {
      els.queryInput.value = urlQuery;
      els.searchClear.style.display = "block";
      // Wait for Pagefind to be ready before searching.
      var autoSearchInterval = setInterval(function () {
        if (pagefind) {
          clearInterval(autoSearchInterval);
          doSearch(false, true);
        }
      }, 100);
      // Safety timeout — stop trying after 5 seconds.
      setTimeout(function () { clearInterval(autoSearchInterval); }, 5000);
    }

    console.log("[scolta] Initialized");
    return ready;
  }

  // Expose public API.
  global.Scolta = {
    init,
    searchTerm,
    submitFollowUp,
    toggleFilter,
    clearSearch,
    doSearch,
    showMore,
    // The text and HTML rules, exposed for static/js/test/scolta.test.js.
    _text: { summaryRequest, escapeHtml, htmlToText, highlightText, truncateExcerpt, bestExcerpt, formatInline },
    // The index reload, exposed for static/js/test/scolta.test.js.
    _index: {
      withIndexReload,
      setPagefind(p) { pagefind = p; },
    },
  };

})(typeof window !== 'undefined' ? window : this);
