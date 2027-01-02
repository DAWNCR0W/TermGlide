// A bounded, read-only conversion of the main document. Emit text and safe
// web destinations. Never copy raw HTML, remote image embeds or form values.
function (scope, limit) {
    const rejected = new Set(['script','style','noscript','template','iframe','object','embed',
        'canvas','input','textarea','select','option','datalist','svg','audio','video']);
    const blocks = new Set(['p','div','section','article','header','footer','main','aside',
        'nav','address','figure','figcaption','details','summary','dl','dt','dd']);
    const tick = String.fromCharCode(96);
    const overflow = {};
    let nodes=0, textBudget=1048576;
    function take(text) {
        textBudget -= text.length;
        if (textBudget < 0) throw overflow;
        return text;
    }
    function bounded(text) {
        if (text.length > limit+4) throw overflow;
        return text;
    }
    function escape(text) {
        return text.replace(/[ \t\n\r\f]+/g,' ')
            .replace(/&/g,'&amp;').replace(/</g,'&lt;').replace(/>/g,'&gt;')
            .replace(/[\\*_\x60\[\]#!|~]/g,'\\$&')
            .replace(/^(\s*)([-+=])(?=\s)/,'$1\\$2')
            .replace(/^(\s*\d+)([.)])(?=\s)/,'$1\\$2');
    }
    function shown(el) {
        if (rejected.has(el.localName) || el.hidden || el.isContentEditable || el.getAttribute('role')==='textbox') return false;
        const style=getComputedStyle(el);
        return style.display!=='none' && style.visibility==='visible' && style.opacity!=='0' &&
            style.contentVisibility!=='hidden' && (style.display==='contents' || el.getClientRects().length>0);
    }
    function block(text) {
        const body=text.trim();
        return body ? '\n\n'+body+'\n\n' : '';
    }
    function separator(space) {
        return space.includes('\n\n') ? 3 : space.includes('\n') ? 2 : space ? 1 : 0;
    }
    function children(el,depth,raw=false) {
        let output='', gap=0;
        for (let node=el.firstChild;node;node=node.nextSibling) {
            const part=render(node,depth+1,raw);
            if (!part) continue;
            if (raw) {
                output=bounded(output+part);
                continue;
            }
            const body=part.trim();
            if (!body) { gap=Math.max(gap,separator(part)); continue; }
            const start=part.length-part.trimStart().length;
            gap=Math.max(gap,separator(part.slice(0,start)));
            const space=gap===3 ? '\n\n' : gap===2 ? '\n' : gap===1 ? ' ' : '';
            output=bounded(output+(output ? space : '')+body);
            gap=separator(part.slice(start+body.length));
        }
        return output;
    }
    function mono(body,inline,language) {
        if (!body) return '';
        let length=inline ? 1 : 3;
        for (const run of body.matchAll(/\x60+/g)) length=Math.max(length,run[0].length+1);
        if (length>limit) throw overflow;
        const fence=tick.repeat(length);
        if (inline) {
            const pad=body.startsWith(tick)||body.endsWith(tick) ? ' ' : '';
            return fence+pad+body.replace(/\r?\n/g,' ')+pad+fence;
        }
        return block(fence+language+'\n'+body+(body.endsWith('\n') ? '' : '\n')+fence);
    }
    function table(el,depth) {
        let width=0, rows=[];
        for (const row of el.rows) {
            if (++nodes>20000) throw overflow;
            if (!shown(row)) continue;
            const fields=[];
            for (const cell of row.cells) {
                if (++nodes>20000 || fields.length>=64) throw overflow;
                if (shown(cell)) fields.push(children(cell,depth+2).replace(/\s*\n+\s*/g,' '));
            }
            if (!fields.length) continue;
            if (!rows.length && !row.querySelector('th')) rows.push([]);
            width=Math.max(width,fields.length);
            rows.push(fields);
        }
        if (!rows.length) return '';
        rows.splice(1,0,Array(width).fill('---'));
        let body='';
        for (const fields of rows) {
            while (fields.length<width) fields.push('');
            body=bounded(body+'| '+fields.join(' | ')+' |\n');
        }
        return block(body);
    }
    function render(node,depth,raw) {
        if (++nodes>20000 || depth>64) throw overflow;
        if (node.nodeType===Node.TEXT_NODE) {
            const text=take(node.data);
            return raw ? text : escape(text);
        }
        if (node.nodeType!==Node.ELEMENT_NODE || !shown(node)) return '';
        const tag=node.localName;
        if (tag==='br') return '\n';
        if (raw) return children(node,depth,true);
        if (tag==='hr') return block('---');
        if (tag==='img') return escape(take(node.alt||''));
        if (tag==='pre') {
            const cls=node.querySelector('code')?.className||'';
            const lang=typeof cls==='string' ? (cls.match(/(?:^|\s)language-([\w+-]{1,32})(?:\s|$)/)?.[1]||'') : '';
            return mono(children(node,depth,true),false,lang);
        }
        if (tag==='code' || tag==='kbd') return mono(children(node,depth,true),true,'');
        if (tag==='table' && node.rows) return table(node,depth);
        if (tag==='ol'||tag==='ul') {
            let index=node.start || 1, result='';
            for (const item of node.children) {
                if (++nodes>20000) throw overflow;
                if (item.localName!=='li'||!shown(item)) continue;
                if (item.hasAttribute('value')) index=item.value;
                const marker=tag==='ol' ? (index++)+'. ' : '- ';
                const value=children(item,depth+1).trim();
                if (value) result=bounded(result+marker+value.replace(/\n/g,'\n'+' '.repeat(marker.length))+'\n');
            }
            return block(result);
        }
        const content=children(node,depth);
        if (tag==='a' && node instanceof HTMLAnchorElement && node.hasAttribute('href') &&
            ['https:','http:'].includes(node.protocol) && !node.username && !node.password &&
            node.href.length<=8192) {
            const url=take(node.href).replace(/\(/g,'%28').replace(/\)/g,'%29');
            return '['+(content || escape(node.hostname))+']('+url+')';
        }
        if (!content) return '';
        if (/^h[1-6]$/.test(tag)) return block('#'.repeat(Number(tag[1]))+' '+content.replace(/\n+/g,' '));
        if (tag==='blockquote') return block('> '+content.replace(/\n/g,'\n> '));
        if (tag==='strong'||tag==='b') return '**'+content+'**';
        if (tag==='em'||tag==='i') return '*'+content+'*';
        if (tag==='del'||tag==='s') return '~~'+content+'~~';
        return blocks.has(tag) ? block(content) : content;
    }
    try {
        const root = scope === document ? document.body : scope;
        const text = root ? render(root,0,false).trim().toWellFormed() : '';
        return {text: text ? text+'\n' : '', clipped:false};
    } catch (error) {
        if (error!==overflow) throw error;
        return {text:'',clipped:true};
    }
}
