"""逐块冒烟：把页面上每个复刻件的交互都点一遍，打印 key=value。

用法：先 `python site/build.py`，再 `python tools/site_smoke.py`。
全部 true / 非 0 / 无 false / 无 ERROR 才算过。

为什么要这么细：界面是 HTML/CSS 复刻（site/replica.css），交互共用一个 IIFE，
顶层 var 重名会静默互相覆盖；处理器重复绑定会互相抵消（开关点了没反应就是这个）。
这两类错都只有真的点一下才看得见。
"""
import re
import subprocess
import sys
from pathlib import Path

EDGE = r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe"
ROOT = Path(__file__).resolve().parent.parent
OUT = ROOT / "_site"

SCRIPT = """
<div id="diag">pending</div>
<script>
function sleep(ms){return new Promise(function(r){setTimeout(r,ms)})}
function vis(sel,root){return [].slice.call((root||document).querySelectorAll(sel)).filter(function(e){return !e.hidden}).length}
(async function(){
  var o=[];
  function log(k,v){o.push(k+'='+v)}
  try{
    /* ---- 结构底线 ---- */
    var imgs=[].slice.call(document.querySelectorAll('img'));
    log('page.shots', imgs.filter(function(e){return /shots\\//.test(e.getAttribute('src')||'')}).length);
    log('page.overflow', document.documentElement.scrollWidth - document.documentElement.clientWidth);
    log('replica.windows', document.querySelectorAll('.zui').length);

    /* ---- 剪贴板：分组 / 搜索 / 选中 / 键盘 ---- */
    var cb=document.querySelector('[data-zcb]');
    var rows=[].slice.call(cb.querySelectorAll('.zcb-row'));
    log('zcb.rows.all', vis('.zcb-row',cb));
    cb.querySelector('[data-tab=image]').click(); await sleep(50);
    log('zcb.tab.image', vis('.zcb-row',cb));
    cb.querySelector('[data-tab=all]').click(); await sleep(50);
    var q=cb.querySelector('.zcb-search input'); q.value='git';
    q.dispatchEvent(new Event('input')); await sleep(50);
    log('zcb.search.git', vis('.zcb-row',cb));
    q.value=''; q.dispatchEvent(new Event('input')); await sleep(50);
    rows[2].click(); await sleep(30);
    log('zcb.select', cb.querySelectorAll('.zcb-row.on').length);
    log('zcb.tabs', cb.querySelectorAll('.zcb-tab').length);
    cb.focus();
    cb.dispatchEvent(new KeyboardEvent('keydown',{key:'ArrowDown',bubbles:true})); await sleep(30);
    log('zcb.keydown', rows.indexOf(cb.querySelector('.zcb-row.on')));
    cb.dispatchEvent(new KeyboardEvent('keydown',{key:'Enter',bubbles:true})); await sleep(30);
    log('zcb.paste', /已粘贴/.test(cb.querySelector('.zcb-foot').textContent));

    /* ---- 任务栏条 ---- */
    var tb=document.querySelector('[data-ztb]');
    var cell=tb.querySelector('[data-k=cpu]'), before=cell.textContent;
    await sleep(1100);
    log('ztb.tick', cell.textContent!==before);
    log('ztb.cells', tb.querySelectorAll('[data-k]').length);

    /* ---- OCR：四个动作 + 可编辑 ---- */
    var ocr=document.querySelector('[data-zocr]');
    var body=ocr.querySelector('[data-ocr-body]');
    var origin=body.textContent;
    log('zocr.editable', body.getAttribute('contenteditable'));
    ocr.querySelector('[data-ocr-act=table]').click(); await sleep(50);
    log('zocr.table', body.textContent.indexOf('| 项目')>=0);
    ocr.querySelector('[data-ocr-tr]').click(); await sleep(50);
    log('zocr.translate', body.textContent.indexOf('release notes')>=0);
    ocr.querySelector('[data-ocr-act=ai]').click(); await sleep(50);
    log('zocr.ai', body.textContent.indexOf('要点')>=0);
    ocr.querySelector('[data-ocr-act=ai]').click(); await sleep(50);
    log('zocr.restore', body.textContent===origin);

    /* ---- 设置面板：切页 / 开关联动 / 分段 / 标签 / 排序 / 禁止 / 提示 / 转换 / 图标 ---- */
    var set=document.querySelector('[data-zset]');
    log('zset.nav', set.querySelectorAll('[data-zset-nav] button').length);
    log('zset.pages', set.querySelectorAll('.zp').length);

    var sw=set.querySelector('[data-sw]');
    var was=sw.classList.contains('on');
    sw.click(); await sleep(30);
    log('zset.switch', sw.classList.contains('on')!==was);

    var lockSw=set.querySelector('[data-lock=snap]');
    var lockedRow=set.querySelector('[data-locked=snap]').closest('.zset-row');
    log('zset.locked.init', lockedRow.classList.contains('disabled'));
    lockSw.click(); await sleep(30);
    log('zset.locked.on', !lockedRow.classList.contains('disabled'));
    lockSw.click(); await sleep(30);

    var seg=set.querySelector('[data-seg]');
    var segBtns=[].slice.call(seg.querySelectorAll('button'));
    segBtns[1].click(); await sleep(30);
    log('zset.seg', seg.querySelectorAll('button.on').length===1 && segBtns[1].classList.contains('on'));

    var chips=set.querySelector('[data-chips]');
    var on0=chips.querySelectorAll('.zset-chip.on').length;
    chips.querySelector('.zset-chip:not(.on)').click(); await sleep(30);
    log('zset.chips', chips.querySelectorAll('.zset-chip.on').length===on0+1);

    var order=set.querySelector('[data-order]');
    var firstName=order.querySelector('.item .name').textContent;
    order.querySelector('.item [data-mv="1"]').click(); await sleep(30);
    log('zset.order', order.querySelector('.item .name').textContent!==firstName);

    var nav=set.querySelector('[data-zset-nav] button[data-page=traffic]');
    nav.click(); await sleep(30);
    log('zset.page.traffic', vis('.zp[data-page=traffic]',set)===1 && vis('.zp',set)===1);
    var ban=set.querySelector('[data-ban]');
    var item=ban.closest('.item');
    ban.click(); await sleep(30);
    log('zset.ban', item.classList.contains('blocked') && ban.textContent==='恢复');

    nav=set.querySelector('[data-zset-nav] button[data-page=clipboard]');
    nav.click(); await sleep(30);
    set.querySelector('[data-toast]').click(); await sleep(60);
    log('zset.toast', set.querySelector('[data-zset-toast]').classList.contains('show'));

    nav=set.querySelector('[data-zset-nav] button[data-page=imgconv]');
    nav.click(); await sleep(30);
    set.querySelector('[data-conv-run]').click(); await sleep(1200);
    log('zset.conv', /MB →/.test(set.querySelector('[data-conv-result]').textContent));

    nav=set.querySelector('[data-zset-nav] button[data-page=appicon]');
    nav.click(); await sleep(30);
    set.querySelector('[data-icon-run]').click(); await sleep(50);
    log('zset.icon', vis('[data-icon-out]',set)===1);

    /* ---- 标注：工具单选 + 四角拖动 + 画矩形 + 撤销 ---- */
    var bar=document.querySelector('[data-za-bar]');
    var tools=[].slice.call(bar.querySelectorAll('[data-tool]'));
    tools[2].click(); await sleep(30);
    log('za.single', bar.querySelectorAll('[data-tool].on').length);
    log('za.tools', tools.length);

    var scene=bar.closest('.za-scene');
    var sel=scene.querySelector('.za-sel');
    var sizeEl=scene.querySelector('.za-size');
    var w0=sel.offsetWidth;
    var h=sel.querySelector('.h.se');
    var r=h.getBoundingClientRect();
    h.dispatchEvent(new PointerEvent('pointerdown',{bubbles:true,pointerId:2,clientX:r.left+4,clientY:r.top+4}));
    h.dispatchEvent(new PointerEvent('pointermove',{bubbles:true,pointerId:2,clientX:r.left+64,clientY:r.top+44}));
    h.dispatchEvent(new PointerEvent('pointerup',{bubbles:true,pointerId:2}));
    await sleep(30);
    log('za.resize', sel.offsetWidth!==w0 && /\\d+ × \\d+/.test(sizeEl.textContent));

    var rs=sel.getBoundingClientRect();
    tools[1].click(); await sleep(20);
    sel.dispatchEvent(new PointerEvent('pointerdown',{bubbles:true,pointerId:3,clientX:rs.left+20,clientY:rs.top+20}));
    sel.dispatchEvent(new PointerEvent('pointermove',{bubbles:true,pointerId:3,clientX:rs.left+120,clientY:rs.top+90}));
    sel.dispatchEvent(new PointerEvent('pointerup',{bubbles:true,pointerId:3}));
    await sleep(30);
    log('za.draw', sel.querySelectorAll('.za-mark').length);
    var mk=sel.querySelector('.za-mark');
    log('za.inside', mk.offsetLeft>=0 && mk.offsetTop>=0 &&
      mk.offsetLeft+mk.offsetWidth<=sel.offsetWidth+1 &&
      mk.offsetTop+mk.offsetHeight<=sel.offsetHeight+1);
    bar.querySelector('[aria-label="撤销"]').click(); await sleep(30);
    log('za.undo', sel.querySelectorAll('.za-mark').length);

    /* ---- 元素识别：悬停 + 滚轮换层级 ---- */
    var zel=document.querySelector('[data-zel]');
    var el=zel.querySelector('[data-el]');
    var er=el.getBoundingClientRect();
    el.dispatchEvent(new MouseEvent('mousemove',{bubbles:true,clientX:er.left+6,clientY:er.top+4}));
    await sleep(40);
    var ztip=document.querySelector('[data-zel-tip]');
    log('zel.box', zel.querySelector('[data-zel-box]').classList.contains('on'));
    log('zel.tip', /×/.test(ztip.textContent) && ztip.querySelectorAll('.ch').length===3);
    log('zel.lv1', zel.querySelector('[data-zel-lv]').textContent);
    zel.dispatchEvent(new WheelEvent('wheel',{bubbles:true,deltaY:120,cancelable:true}));
    await sleep(40);
    log('zel.lv2', zel.querySelector('[data-zel-lv]').textContent);
    log('zel.row', /^块 · /.test(ztip.querySelector('.lb').textContent));
    zel.dispatchEvent(new WheelEvent('wheel',{bubbles:true,deltaY:120,cancelable:true}));
    zel.dispatchEvent(new WheelEvent('wheel',{bubbles:true,deltaY:120,cancelable:true}));
    await sleep(40);
    log('zel.lv4', zel.querySelector('[data-zel-lv]').textContent);
    log('zel.win', ztip.querySelector('.lb').textContent.indexOf('季度目标与排期.docx')===0);
    ztip.querySelectorAll('.ch')[1].dispatchEvent(new MouseEvent('click',{bubbles:true}));
    await sleep(40);
    log('zel.chip', ztip.querySelectorAll('.ch')[1].textContent);

    /* ---- 手势：点方向 + 真的拖一笔 ---- */
    var gh=document.querySelector('[data-zgh]');
    var line=gh.querySelector('.zgh-line');
    var d0=line.getAttribute('d');
    gh.querySelector('[data-dir=D]').click(); await sleep(30);
    log('zgh.path', line.getAttribute('d')!==d0);
    log('zgh.hint', gh.querySelector('.zgh-hint').textContent);
    log('zgh.on', gh.querySelectorAll('.zgh-dirs .on').length);

    var cvs=gh.querySelector('.zgh-canvas');
    var cr=cvs.getBoundingClientRect();
    function pe(t,x,y){cvs.dispatchEvent(new PointerEvent(t,{bubbles:true,pointerId:9,clientX:x,clientY:y}))}
    pe('pointerdown', cr.left+60, cr.top+180);
    pe('pointermove', cr.left+60, cr.top+120);
    pe('pointermove', cr.left+64, cr.top+60);
    pe('pointerup', cr.left+64, cr.top+60);
    await sleep(40);
    log('zgh.draw', gh.querySelector('.zgh-hint').textContent);
  }catch(e){ o.push('ERROR '+e.message) }
  document.getElementById('diag').textContent=o.join(' ');
})();
</script>
"""


def main() -> int:
    src = (OUT / "index.html").read_text(encoding="utf-8")
    page = OUT / "_smoke.html"
    page.write_text(src.replace("</body>", SCRIPT + "</body>"), encoding="utf-8")
    out = subprocess.run(
        [EDGE, "--headless=new", "--disable-gpu", "--virtual-time-budget=20000",
         "--window-size=1280,2000", "--dump-dom", page.as_uri()],
        capture_output=True, text=True, encoding="utf-8", errors="replace",
    )
    # 探针页面留在 _site 里会被一起发布出去，跑完就删
    page.unlink(missing_ok=True)
    m = re.search(r'id="diag"[^>]*>(.*?)</div>', out.stdout or "", re.S)
    if not m:
        print("没有拿到诊断结果")
        return 1
    result = m.group(1)
    print(result)
    return 0 if ("ERROR" not in result and "false" not in result) else 1


if __name__ == "__main__":
    sys.exit(main())
