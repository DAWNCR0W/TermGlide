// This object lives in Chrome's isolated execution context until the hint
// panel closes. Keep the node references here, outside the page's scripts.
(() => {
    const selector = [
        'a[href]', 'button', 'input:not([type=hidden])', 'textarea', 'select',
        'summary', 'audio[controls]', 'video[controls]',
        '[role=link]', '[role=button]', '[role=checkbox]', '[role=radio]',
        '[role=switch]', '[role=menuitem]', '[role=tab]',
        '[contenteditable]:not([contenteditable=false])', '[tabindex]', '[onclick]'
    ].join(',');
    const width = innerWidth, height = innerHeight;
    const hits = [];
    const usable = el => el.isConnected &&
        !el.matches(':disabled,[aria-disabled=true]') &&
        !el.closest('[inert],[aria-hidden=true]') &&
        el.checkVisibility({checkOpacity: true, checkVisibilityCSS: true}) &&
        getComputedStyle(el).pointerEvents !== 'none';
    // Accessible names can stay constant while a visible caption changes.
    // Keep both local to this isolated context. Never inspect typed values.
    const label = el => {
        const buttonInput = el instanceof HTMLInputElement &&
            ['button', 'submit', 'reset'].includes(el.type);
        const editable = 'input,textarea,select,[contenteditable],[role=textbox]';
        const caption = buttonInput ? el.value :
            el.isContentEditable || el.matches(editable) || el.querySelector(editable)
                ? '' : el.innerText || '';
        const fields = [el.getAttribute('role'), el.getAttribute('type'),
            el.getAttribute('aria-label'), el.title, caption];
        return fields.some(field => field && field.length > 1024) ? null : JSON.stringify(fields);
    };
    const href = el => el instanceof HTMLAnchorElement ? el.href : '';
    const webLink = el => el instanceof HTMLAnchorElement && el.href.length <= 8192 &&
        ['http:', 'https:'].includes(el.protocol) && !el.username && !el.password;
    function describe(el) {
        const name = el.getAttribute('aria-label') || el.getAttribute('title');
        const editable = 'input,textarea,select,[contenteditable],[role=textbox]';
        const canReadText = el.matches('button,a,summary,[role=button],[role=link]') &&
            !el.isContentEditable && !el.matches(editable) && !el.querySelector(editable);
        return (name || (canReadText && el.innerText) || el.localName).trim().slice(0,96).toWellFormed();
    }
    const hit = (el,x,y) => {
        const node = document.elementFromPoint(x,y);
        return node && (node === el || (el.contains(node) && node.closest(selector) === el));
    };
    const elements = document.querySelectorAll(selector);
    for (let i=0; i<elements.length && i<4000 && hits.length<200; i++) {
        const el = elements[i];
        if (el.matches('[tabindex]') && el.tabIndex < 0 &&
            !el.matches('a,button,input,textarea,select,[role],[onclick],[contenteditable]')) continue;
        const boxes = el.getClientRects();
        for (let j=0; j<boxes.length && j<8; j++) {
            const rect = boxes[j];
            const left = Math.max(0, rect.left), right = Math.min(width, rect.right);
            const top = Math.max(0, rect.top), bottom = Math.min(height, rect.bottom);
            if (right-left < 3 || bottom-top < 3 || !usable(el)) continue;
            const y = Math.floor((top+bottom)/2);
            const x = [0.5,0.2,0.8].map(f => Math.floor(left+(right-left)*f))
                .find(px => hit(el,px,y));
            if (x === undefined) continue;
            const fingerprint = label(el);
            if (fingerprint === null || href(el).length > 8192) break;
            hits.push({el, x, y, left, right, box:j, rect, label:fingerprint, href:href(el)});
            break;
        }
    }
    hits.sort((a,b) => a.y-b.y || a.x-b.x);
    return {
        positions: hits.map(item => [
            item.left/width, item.y/height, item.right/width,
            describe(item.el), webLink(item.el) ? item.el.origin : null
        ]),
        resolve(index) {
            const item = hits[index];
            if (!item || width !== innerWidth || height !== innerHeight) return null;
            const {el,x,y,box,rect} = item;
            if (!usable(el) || !hit(el,x,y) || label(el)!==item.label || href(el)!==item.href) return null;
            const now = el.getClientRects()[box];
            if (!now || ['x','y','width','height'].some(key => Math.abs(now[key]-rect[key])>0.5)) return null;
            const url = webLink(el) ? item.href : null;
            return {x,y,url};
        }
    };
})()
