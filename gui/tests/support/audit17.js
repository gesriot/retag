window.h17 = auditReviewHelpers('Audit17');
const suffix17 = '\n\n Кириллица 🎵 "<&> \n\n';
const bodies17 = ['\nAlpha','\n\nBeta\nGamma','Delta','\n','e\u0301'];
const kind17 = i => [1,3,7].includes(i) ? 'USLT' : 'COMM';
const select17 = async ids => {probeSelect(ids);await h17.wait(()=>JSON.stringify(state.selectedIds)===JSON.stringify(ids),'selection')};
const control17 = (box,label) => [...box.querySelectorAll('button')].find(b=>b.textContent===label);
async function extras17(id) {
  if ($('reportModal').classList.contains('on')) handleGlobalEscape();
  await h17.pick(id);
  openMetadata();
  await h17.wait(()=>summaryData?.files[0]?.id===id,'extras open');
  const category=[...$('sumBody').querySelectorAll('summary')].find(x=>x.textContent.includes('Комментарии и тексты'));
  if(category && !category.parentElement.open) category.click();
}
function editor17(id,kind,fresh=false) {
  if(fresh) control17($('sumBody'), kind==='COMM'?'+ Комментарий (und)':'+ Текст песни (und)').click();
  const el=$((fresh?'newex_':'ex_')+id+'_'+kind+'_und_');
  if(!el||!el.getBoundingClientRect().height)throw Error('Editor hidden '+id+' '+kind);
  return el;
}
function type17(el,v) {
  el.focus();el.value=v;el.dispatchEvent(new Event('input',{bubbles:true}));
}
async function finish17() {
  control17($('sumFoot'),'Готово').click();
  await h17.wait(()=>!summaryData,'closed');
}
async function noops17(ids) {
  for(let i=6;i<11;i++){
    const id=ids[i],kind=kind17(i);
    await extras17(id);
    for(let n=0;n<2;n++){
      const el=editor17(id,kind);
      if(el.value!==bodies17[i-6])throw Error('untouched value '+i);
      el.focus();el.blur();
      control17(el.parentElement,'Применить').click();
      renderSummaryModal();
    }
    await finish17();
    triggerMenuSave();
    await h17.wait(()=>!summaryData,'no write');
  }
  h17.report('noop17',{});
}
async function edits17(ids) {
  for(let i=6;i<11;i++){
    const id=ids[i],kind=kind17(i);
    await extras17(id);
    const v=i===8?'':bodies17[i-6]+suffix17;
    type17(editor17(id,kind),v);
    renderSummaryModal();
    if(editor17(id,kind).value!==v)throw Error('rerender '+i);
    if(i===6)document.dispatchEvent(new KeyboardEvent('keydown',{key:'s',metaKey:true,bubbles:true,cancelable:true}));
    else if(i===7)editor17(id,kind).blur();
    await finish17();
  }
  await extras17(ids[11]);
  for(const [kind,v] of [['COMM',suffix17],['USLT','\n']]){
    type17(editor17(ids[11],kind,true),v);
    renderSummaryModal();
    const el=$('newex_'+ids[11]+'_'+kind+'_und_');
    if(el.value!==v)throw Error('new editor after refresh');
    if(kind==='COMM')control17(el.parentElement,'Добавить').click();
  }
  await finish17();
  await select17(ids.slice(6));
  await saveGroup17();
}
async function saveGroup17() {
  triggerMenuSave();
  await h17.wait(()=>summaryData?.forSave || $('reportModal').classList.contains('on') || state.busySaving || $('toasts').textContent.includes('Сохранено'), 'save or review');
  if(summaryData?.forSave)h17.save();
}
async function drafts17(ids) {
  if($('reportModal').classList.contains('on'))handleGlobalEscape();
  for(let i=0;i<6;i++) {
    const fresh=[0,1,4].includes(i);
    await extras17(ids[i]);
    const el=editor17(ids[i],kind17(i),fresh);
    if(el.value!==(fresh?'':'Original'))throw Error('original '+i);
    type17(el,'Draft');
    await finish17();
  }
  await select17(ids.slice(0,6));
  h17.report('drafts17',{});
}
async function reload17() {
  await h17.wait(()=>$('reportModal').classList.contains('on'),'external report');
  if(!$('repBody').innerText.includes('Пропущено: 6'))throw Error('expected six skips');
  handleGlobalEscape();
  control17($('inspBody'),'Перечитать и применить правки').click();
  await h17.wait(()=>!state.inspector.anyExternallyModified,'reloaded');
  await h17.open(6);
  if(summaryData.savePlan.readyToWriteIds.length!==2 || !summaryData.pictureIssues.some(p=>p.decision.reason.includes('External')&&p.decision.reason.includes('Draft')))throw Error('collision and plan');
  h17.save();
}
async function resolve17(ids){
  await h17.wait(()=>$('reportModal').classList.contains('on'),'partial report');
  handleGlobalEscape();
  await h17.open(6);
  for(const i of [0,4,1,2]){
    const row=summaryData.pictureIssues.find(p=>p.fileId===ids[i]&&p.decision.id.startsWith('reload_mismatch:'));
    const card=[...$('sumBody').querySelectorAll('.banner')].find(b=>b.textContent.includes(row.fileName)&&b.textContent.includes('Отбросить правку'));
    control17(card, [0,4].includes(i)?'Отбросить правку':'Применить правку').click();
    await h17.wait(()=>!summaryData.pictureIssues.some(p=>p.fileId===ids[i]),'confirmed');
  }
  h17.save();
}
async function reopened17(ids) {
  if($('reportModal').classList.contains('on'))handleGlobalEscape();
  for(let i=0;i<12;i++){
    await extras17(ids[i]);
    const kind=kind17(i);
    if(i===8){if($('ex_'+ids[i]+'_COMM_und_'))throw Error('cleared comment reappeared');}
    else{
      const v=i<6?([0,4].includes(i)?'External':'Draft'):i===11?suffix17:(i===10?'é':bodies17[i-6])+suffix17;
      if(editor17(ids[i],kind).value!==v)throw Error('reimport '+i);
    }
    await finish17();
  }
  h17.report('reopened17',{});
}
