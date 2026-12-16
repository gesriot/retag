// End-to-end, no command mocks. Exercise the real WebKit inputs and both sides of IPC.
const h22 = auditReviewHelpers('Audit22');
async function input22(el) {
  el.focus();
  el.setSelectionRange(el.value.length,el.value.length);
  if (!document.execCommand('insertText',false,'1')) throw Error('insert '+el.id);
}
async function erase22(el) {
  el.focus();
  el.setSelectionRange(el.value.length,el.value.length);
  if (!el.value.endsWith('1') || !document.execCommand('delete')) throw Error('erase '+el.id);
  el.blur();
}
async function probe22(ids){
  const checks=[];
  for (let i=0;i<19;i++) {
    const id=ids[i], letter=String.fromCharCode(65+i);
    if(i<=8){
      await h22.pick(id);
      const name=i===1?'fAlbum':[3,4,6].includes(i)?'fArtist_0':'fTitle';
      if(i===8)type17($(name),'Changed');
      else {
        await input22($(name));
        const field=()=>i===1?state.inspector.single.album:name==='fArtist_0'?state.inspector.single.artists[0]:state.inspector.single.title;
        await h22.wait(()=>field()?.endsWith('1'),'interim '+letter);
        await erase22($(name));
        flushAllPendingEdits();
        await h22.wait(()=>!field()?.endsWith('1'),'return '+letter);
        if(i===7)type17($('fAlbum'),'Changed');
      }
    } else if(i===15 || i===16){
      await h22.pick(id);
      key18('e');
      await h22.wait(()=>summaryData?.files[0]?.id===id,'extras');
      const box=$('ex_'+id+'_'+(i===15?'TCOM':'TCON'));
      box.closest('details').open=true;
      const el=box.querySelector('input');
      await input22(el);
      await erase22(el);
      await finish17();
    } else {
      await extras17(id);
      const kind=[10,12,14,18].includes(i)?'USLT':'COMM';
      const el=()=>editor17(id,kind);
      if(i===18)type17(el(),'Changed');
      else {
        const old=el().value;
        type17(el(),old+'1');
        if(i<=12){
          control17(el().parentElement,'Применить').click();
          await h22.wait(()=>el().defaultValue.endsWith('1') && summaryData.extraCategories.some(c=>c.items.some(r=>r.item.editableValues?.[0]?.endsWith('1'))),'commit '+letter);
        }
        if (!el().value.endsWith('1')) throw Error('lost interim '+letter+' '+el().value);
        type17(el(),el().value.slice(0,-1));
      }
      control17(el().parentElement,'Применить').click();
      await finish17();
    }
    flushAllPendingEdits();
    await select17([ids[(i+1)%19]]);
    const changed=!!state.rows.find(r=>r.id===id).modified;
    checks.push({letter,changed,ok:changed==='HIS'.includes(letter)});
  }
  await select17(ids);
  h22.report('ready22',{checks});
}
async function choose22(ids) {
  if ($('reportModal').classList.contains('on')) handleGlobalEscape();
  for (const i of [1,0]){
    await h22.pick(ids[i]);
    const title=i===0?'Draft-A':'Draft-B';
    type17($('fTitle'),title);
    await h22.wait(()=>state.inspector.single.title===title,'draft '+i);
  }
  if(state.unsavedCount!==2 || state.selectedIds[0]!==ids[0])throw Error('initial selection');
  const row=document.querySelector('.vrow[data-id="'+ids[1]+'"]');
  row.dispatchEvent(new MouseEvent('mousedown',{bubbles:true}));
  key18('s');
}

function click22(id, modifiers={}) {
  const row = document.querySelector(`.vrow[data-id="${id}"]`);
  if (!row) throw Error('Selection row missing ' + id);
  row.dispatchEvent(new MouseEvent('mousedown',{bubbles:true,...modifiers}));
}

async function setTitle22(id, title) {
  await h22.pick(id);
  type17($('fTitle'),title);
  await h22.wait(()=>state.inspector.single?.title===title,'received title ' + title);
}

async function scope22(ids) {
  const [a,b,c] = ids;
  await setTitle22(b,'Draft-B');
  await setTitle22(a,'Draft-A');
  click22(a,{metaKey:true});
  key18('s');
  await h22.wait(()=>!pendingSelection && state.selectedIds.length===0,'empty selection');
  if (summaryData || $('reportModal').classList.contains('on') || state.unsavedCount!==2) {
    throw Error('Save ran with an empty selection');
  }
  click22(a);
  click22(b);
  click22(c);
  key18('e');
  click22(b); // request after opening and before the first response
  await h22.wait(()=>summaryData?.files.length===1 && !pendingSelection,'fixed summary');
  if (summaryData.files[0].id!==c || state.selectedIds[0]!==c) throw Error('Summary changed scope');
  await finish17();
  click22(b);
  key18('i');
  await h22.wait(()=>$('inspectModal').classList.contains('on'),'latest disk inspector');
  if (!$('inspModalTitle').textContent.includes('Rapid-B.mp3')) throw Error('Inspected old selection');
  key18('Escape');
  click22(a);
  requestRemoveSelected();
  await h22.wait(()=>$('unsavedModal').classList.contains('on'),'remove scope');
  if (String(pendingUnsaved.ids)!==String([a]) || String(pendingUnsaved.removeIds)!==String([a])) {
    throw Error('Removal used the old selection');
  }
  key18('Escape');
  click22(c);
  requestRemoveSelected();
  await h22.wait(()=>state.totalFiles===2,'removed clean C');
  h22.report('scope22',{});
}

async function all22(ids) {
  await h22.pick(ids[0]);
  $('btnSelectAll').click();
  key18('s');
}

async function newer22(ids) {
  await setTitle22(ids[1],'Later-B');
  await setTitle22(ids[0],'Later-A');
  key18('s');
  click22(ids[1]);
  await h22.wait(()=>!pendingSelection && state.inspector.single?.id===ids[1],'switched during save');
  type17($('fTitle'),'Newest-B');
  await h22.wait(()=>state.inspector.single?.title==='Newest-B','newer draft');
  h22.report('newer22',{});
}

async function reload22(ids) {
  await h22.pick(ids[0]);
  if ($('fTitle').value!==String.raw`One\r\nTwo / Three` || !$('fTitle').dataset.lineBreaks) {
    throw Error('Reimport lost the displayed breaks');
  }
  const original = $('fTitle').value;
  await input22($('fTitle'));
  await erase22($('fTitle'));
  key18('s'); // the intermediate edit never leaves the debounce window
  await h22.wait(()=>state.unsavedCount===0 && $('fTitle').value===original,'rapid round trip after reimport');
  await extras17(ids[13]);
  if (editor17(ids[13],'COMM').value!==String.raw`One\r`+'\nTwo') throw Error('Reimport lost CRLF');
  await finish17();
  h22.report('reloaded22',{});
}
