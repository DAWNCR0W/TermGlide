// Static CDP function in an isolated world. Keep text and DOM ranges in the
// browser, return only the match count, selection and visible rectangles.
function ({query, index}) {
    const limit = 512 * 1024, maxHits = 2000, maxNodes = 16000;
    const root = document.body;
    const empty = {count:0, current:0, clipped:false, rects:[]};
    if (!root || !query.trim()) return empty;
    const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
    const range = document.createRange();
    const parts = [];
    let raw = '', block = null, clipped = false;
    for (let n=0; ; n++) {
        const node = walker.nextNode();
        if (!node) break;
        if (n >= maxNodes || raw.length >= limit) { clipped = true; break; }
        const parent = node.parentElement;
        if (!parent || !node.length || parent.isContentEditable ||
            parent.closest('script,style,noscript,template,textarea,select,[role="textbox"]')) continue;
        if (!parent.checkVisibility({checkOpacity:true, checkVisibilityCSS:true})) continue;
        range.selectNodeContents(node);
        if (!range.getClientRects().length) continue;
        const container = parent.closest('p,h1,h2,h3,h4,h5,h6,li,pre,div,tr,td,article,section,main,nav,header,footer');
        if (raw && (block !== container || node.previousSibling?.nodeName === 'BR')) raw += ' ';
        block = container;
        const start = raw.length;
        const size = Math.min(node.length, Math.max(0, limit-start));
        if (size > 0) {
            raw += node.substringData(0,size);
            parts.push({node,start,end:raw.length});
        }
        if (size < node.length) {clipped = true; break;}
    }
    // Only inter-word whitespace is flexible. Characters with regular
    // expression syntax in the search phrase always match literally.
    const quote = word => word.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
    const pattern = new RegExp(query.trim().split(/\s+/u).map(quote).join('\\s+'), 'giu');
    const hits = [];
    for (let hit; (hit=pattern.exec(raw));) {
        if (hits.length === maxHits) {clipped=true;break;}
        hits.push([hit.index,pattern.lastIndex]);
    }
    if (!hits.length) return {...empty,clipped};
    const count = hits.length;
    const current = ((index%count)+count)%count;
    const [start,end] = hits[current];
    const first = parts.find(p=>p.end>start);
    const last = parts.find(p=>p.end>=end);
    if (!first || !last) return {...empty,clipped:true};
    range.setStart(first.node, start-first.start);
    range.setEnd(last.node, end-last.start);

    // Center only offscreen results, including text inside long scrollable
    // articles. Do not change focus, the user's selection or document styles.
    const element = first.node.parentElement;
    element.scrollIntoView({block:'nearest',inline:'nearest',behavior:'instant'});
    function reveal(scroller, box) {
        const hit = range.getBoundingClientRect();
        const top = hit.top<box.top+8 || hit.bottom>box.bottom-8
            ? (hit.top+hit.bottom-box.top-box.bottom)/2 : 0;
        const left = hit.left<box.left || hit.right>box.right
            ? (hit.left+hit.right-box.left-box.right)/2 : 0;
        if (top || left) scroller.scrollBy({top,left,behavior:'instant'});
    }
    let ancestor = element;
    for (let n=0; n<32 && ancestor && ancestor !== document.scrollingElement; n++) {
        if (ancestor.scrollHeight > ancestor.clientHeight || ancestor.scrollWidth > ancestor.clientWidth)
            reveal(ancestor, ancestor.getBoundingClientRect());
        ancestor = ancestor.parentElement;
    }
    reveal(window,{left:0,top:0,right:innerWidth,bottom:innerHeight});
    const rects=[];
    for (const rect of range.getClientRects()) {
        if (rects.length >= 40) break;
        const x=Math.max(0,rect.left/innerWidth), y=Math.max(0,rect.top/innerHeight);
        const right=Math.min(1,rect.right/innerWidth), bottom=Math.min(1,rect.bottom/innerHeight);
        if (x<right && y<bottom) rects.push([x,y,right,bottom]);
    }
    return {count,current,clipped,rects};
}
