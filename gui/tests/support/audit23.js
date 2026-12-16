// Exercise real input, IPC, plan and write. Change only the word inside each field.
const h23 = auditReviewHelpers('Audit23');
function replace23(el, value) {
  const start = el.value.indexOf('Old');
  if (start < 0) throw Error('No original word in '+el.id);
  el.focus();
  el.setSelectionRange(start, start + 3);
  if (!document.execCommand('insertText', false, value)) throw Error('Insert '+el.id);
  el.blur();
}
async function extra23(id, i) {
  const frame = ['COMM','USLT','TCOM','TCON','TCOM','TCON','COMM','COMM','USLT'][i-10];
  const label = {COMM:'Комментарий (und)',USLT:'Текст песни (und)',TCOM:'Композитор',TCON:'Жанр'}[frame];
  const name = id+'_'+frame+(frame==='COMM'||frame==='USLT'?'_und_':'');
  await h23.pick(id);
  key18('e');
  await h23.wait(()=>summaryData?.files[0]?.id===id, 'open '+name);
  if (i!==17) {
    control17($('sumBody'),'+ '+label).click();
    type17($('newex_'+name),'Draft');
    const card = $('card_newex_'+name);
    control17(card,i===16?'Отмена':'Добавить').click();
    if (i===16) return finish17();
  }
  await h23.wait(()=>!!$('ex_'+name),'entry '+name);
  const box = $('ex_'+name);
  box.closest('details').open=true;
  if (i===14 || i===15) {
    const input=box.querySelector('input');
    if (input.value!=='Draft') throw Error('Missing row '+name);
    input.focus();
    input.select();
    if (!document.execCommand('delete') || input.value!=='') throw Error('Delete '+name);
    input.dispatchEvent(new Event('change',{bubbles:true}));
    input.blur();
  } else if (i!==18) {
    control17(box.closest('.extra-row-card')||box.parentElement,'Очистить').click();
  }
  await finish17();
}

async function probe23(ids) {
  if ($('reportModal').classList.contains('on')) handleGlobalEscape();
  for (let i=0; i<8; i++) {
    await h23.pick(ids[i]);
    replace23($([1,3,7].includes(i)?'fAlbum':'fTitle'), i===6?' Cafe\u0301 ':'New');
  }
  await select17(ids.slice(8,10));
  replace23($('bf_album'),'New');
  await settleFormTest();
  if ($('btnFinishBatch').disabled) throw Error('No batch change');
  $('btnFinishBatch').click();
  for (let i=10; i<19; i++) await extra23(ids[i],i);
  await select17(ids);
  const checks=ids.map((id,i)=>{
    const letter=String.fromCharCode(65+i);
    const changed=!!state.rows.find(r=>r.id===id).modified;
    return {letter,changed,ok:changed===(i<10 || i>=17)};
  });
  h23.report('ready23',{checks});
}

function assert23(condition, scenario) {
  if (!condition) throw Error(scenario);
}

async function shot23(name) {
  $('toasts').replaceChildren();
  await new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)));
  h23.report('reviewShot23',{name});
  await h23.wait(() => window.reviewShot23 === name, 'screenshot '+name);
}

async function openEditor23(ids, trigger) {
  trigger();
  await h23.wait(() => summaryData?.files.map(f=>f.id).join()===ids.join(), 'editor selection');
  assert23(!summaryData.forSave && !$('sumBody').querySelector('.kpi-grid'), 'editor displayed save counters');
  assert23($('extrasSection').open, 'editor categories closed');
  assert23($('sumTitle').textContent===`Дополнительные метаданные и перенос (${ids.length} ${declFiles(ids.length)})`, 'editor title');
}

async function add23(id, kind, caption) {
  control17($('sumBody'),'+ '+caption).click();
  const name = 'newex_'+id+'_'+kind;
  type17($(name),'Draft');
  control17($('card_'+name),'Добавить').click();
  await h23.wait(()=>$('ex_'+id+'_'+kind), 'added '+kind);
}

async function noWrite23() {
  $('toasts').replaceChildren();
  key18('s');
  await h23.wait(()=>$('toasts').textContent.includes('Без изменений: 1') || summaryData, 'clean save');
  assert23(!summaryData, 'clean save opened a review');
}

async function review23(ids) {
  const [guard,legacy,reading,conflict,long] = ids;
  await h23.wait(() => innerWidth <= 905, 'small window');
  await select17([]);
  key18('e');
  assert23($('miExtras').disabled && !pendingMetadataOpen && !summaryData, 'editor available without selection');

  await h23.pick(guard);
  key18('m');
  assert23(!pendingMetadataOpen && !summaryData && !$('miEncoding'), 'Cmd+M still opens the editor');
  assert23(!$('inspectorReview'), 'clean file offered an empty review');
  $('menuBtn').click();
  assert23($('miExtras').textContent.includes('Дополнительные метаданные и перенос…'), 'embedded menu title');
  await openEditor23([guard], ()=>$('miExtras').click());
  assert23($('extrasSection').textContent.includes('метаданные отсутствуют') && $('metadataReviewBar').hidden, 'empty editor');
  await finish17();
  await noWrite23();

  await openEditor23([guard], ()=>key18('e'));
  await add23(guard,'COMM_und_','Комментарий (und)');
  control17($('ex_'+guard+'_COMM_und_').parentElement,'Очистить').click();
  await h23.wait(()=>!$('ex_'+guard+'_COMM_und_'),'cancelled comment disappears');
  await add23(guard,'TCOM','Композитор');
  const box = $('ex_'+guard+'_TCOM');
  box.closest('details').open = true;
  const input = box.querySelector('input');
  input.focus();
  key18('a');
  assert23(input.selectionStart===0 && input.selectionEnd===5 && document.activeElement===input, 'Cmd+A did not select the new row text');
  assert23(document.execCommand('delete') && input.value==='', 'immediate deletion did not erase all selected text');
  input.blur();
  await finish17();
  await noWrite23();

  await h23.pick(legacy);
  assert23(!$('inspectorReview'), 'conversion advertised an input issue');
  key18('s');
  await h23.wait(()=>summaryData?.forSave, 'legacy save summary');
  assert23($('sumBody').querySelectorAll('.kpi-box').length===4 && !$('metadataDecisions'), 'legacy summary review state');
  key18('Escape');
  await h23.wait(()=>!summaryData,'cancel legacy conversion');

  await h23.pick(long);
  await openEditor23([long], ()=>key18('e'));
  const categories = $('extrasSection').getBoundingClientRect();
  assert23(categories.top >= 0 && categories.bottom <= innerHeight && $('metadataReviewBar').getBoundingClientRect().height>0,
    'long list hides the editor categories in a small window');
  assert23(!$('metadataDecisions').open && summaryData.encodingItems.length===48, 'long review started expanded');
  $('metadataReviewButton').click();
  assert23(document.activeElement.dataset.fileId===String(long), 'long review focused another file');
  await finish17();

  await h23.pick(conflict);
  await openEditor23([conflict], ()=>$('inspectorReview').click());
  assert23(document.activeElement.matches(`.conf-card[id^="conflict_${conflict}_"]`), 'conflict review did not focus the card');
  await finish17();

  await h23.pick(reading);
  await openEditor23([reading], ()=>key18('e'));
  await add23(reading,'USLT_und_','Текст песни (und)');
  $('ex_'+reading+'_USLT_und_').closest('details').open = true;
  await shot23('metadata-editor');
  $('metadataReviewButton').click();
  assert23(document.activeElement.dataset.fileId===String(reading), 'encoding shortcut did not focus the file');
  const addressed = document.activeElement.getBoundingClientRect();
  const viewport = $('sumBody').getBoundingClientRect();
  assert23(addressed.top >= viewport.top && addressed.bottom <= viewport.bottom, 'encoding choice is clipped');
  await shot23('metadata-addressed');
  const radio = [...document.activeElement.querySelectorAll('label')].find(el=>el.textContent.includes('Windows-1251'));
  radio.querySelector('input').click();
  const label = () => $('sumBody').querySelector('.enc-card .pill');
  await h23.wait(()=>label()?.textContent==='Подтверждено: Windows-1251', 'confirm input decoding');
  assert23($('metadataReviewBar').hidden, 'resolved warning remained');
  assert23($('metadataDecisions').open && $('ex_'+reading+'_USLT_und_').value==='Draft', 'encoding update lost editor state');
  const selectReading = name => [...$('sumBody').querySelectorAll('.enc-card label.radio-opt')]
    .find(el=>el.textContent.includes(name)).querySelector('input').click();
  selectReading('ISO-8859-1');
  await h23.wait(()=>label()?.textContent==='Подтверждено: ISO-8859-1', 'revised input decoding');
  selectReading('Windows-1251');
  await h23.wait(()=>label()?.textContent==='Подтверждено: Windows-1251', 'restore selected decoding');
  await finish17();
  assert23(document.activeElement===$('vlist'), 'close did not return focus to list');
  await openEditor23([reading], ()=>key18('e'));
  assert23($('ex_'+reading+'_USLT_und_').value==='Draft' && summaryData.encodingItems.some(row=>row.item.confirmed), 'reopen lost draft or reading');
  key18('s');
  assert23(summaryData && !summaryData.forSave, 'Cmd+S left the editor');
  key18('Escape');
  h23.report('reviewPrepared23',{});
}

async function reviewWrite23([guard,legacy,reading,conflict]) {
  await select17([legacy,reading,conflict]);
  key18('s');
  await h23.wait(()=>summaryData?.forSave,'group save summary');
  assert23(summaryData.files.length===3 && $('metadataDecisions').open && $('sumBody').querySelectorAll('.kpi-box').length===4,
    'save summary has the wrong scope or layout');
  control17($('sumFoot'),'Отмена').click();
  await h23.wait(()=>!summaryData, 'cancel group save');
  key18('s');
  await h23.wait(()=>summaryData?.forSave,'reopen group save');
  for (const id of [legacy,conflict]) {
    const input = $('sumBody').querySelector(`tr[data-file-id="${id}"] input`);
    input.closest('details').open = true;
    input.click();
    await h23.wait(()=>summaryData.savePlan.excludedIds.includes(id),'excluded file '+id);
  }
  assert23(summaryData.savePlan.readyToWriteIds.join()===String(reading) && state.selectedIds.length===3, 'exclusion changed the main selection');
  await shot23('metadata-save-summary');
  $('sumFoot').querySelector('.primary').click();
}

async function reviewReopen23(id) {
  if ($('reportModal').classList.contains('on')) key18('Escape');
  await h23.pick(id);
  assert23(!$('inspectorReview') && $('fTitle').value==='Тест', 'imported reading is unresolved');
  await openEditor23([id], ()=>key18('e'));
  assert23($('ex_'+id+'_USLT_und_').value==='Draft' && $('metadataReviewBar').hidden, 'imported lyrics or warning');
  await finish17();
  h23.report('reviewReopened23',{});
}
