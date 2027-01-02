// Track the position of each rendered text node in body.innerText. Layout
// inserts line breaks and whitespace. Count non-space UTF-16 units here and
// convert those positions to byte offsets in the sanitized snapshot in Rust.
(text => {
    const headings = [];
    const selector = 'h1,h2,h3,h4,h5,h6,[role="heading"]';
    if (!document.body?.querySelector(selector)) return headings;
    const compact = s => s.replace(/[\s\u0000-\u001f\u007f-\u009f\u061c\u200e\u200f\u202a-\u202e\u2066-\u2069]/gu, '');
    const stream = compact(text);
    const nodes = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
    const seen = new Set();
    const range = document.createRange();
    let offset = 0, budget = 524288;
    for (let i = 0; i < 12000 && headings.length < 200 && offset < stream.length; i++) {
        const node = nodes.nextNode();
        if (!node) break;
        const parent = node.parentElement;
        if (!parent || parent.matches('style,script,template,noscript')) continue;
        budget -= node.length;
        if (budget < 0) break;
        let part = compact(node.data);
        if (!part) continue;
        range.selectNodeContents(node);
        if (!range.getClientRects().length) continue;
        const style = getComputedStyle(parent);
        if (style.visibility !== 'visible') continue;
        if (style.textTransform === 'uppercase') part = part.toUpperCase();
        if (style.textTransform === 'lowercase') part = part.toLowerCase();
        if (!stream.startsWith(part, offset)) {
            const skip = stream.slice(offset, offset + part.length + 512).indexOf(part);
            if (skip < 0) continue;
            offset += skip;
        }
        const start = offset;
        offset += part.length;
        const heading = parent.closest(selector);
        if (!heading || seen.has(heading)) continue;
        seen.add(heading);
        if (!heading.checkVisibility({checkOpacity:true, checkVisibilityCSS:true})) continue;
        const label = compact(heading.innerText || '');
        if (!label || label.length > 256 || !stream.startsWith(label, start)) continue;
        const level = Number(heading.getAttribute('aria-level') || heading.localName[1]);
        headings.push([level >= 1 && level <= 6 ? Math.floor(level) : 2, start, start+label.length]);
    }
    return headings;
})
