const h19 = auditReviewHelpers('Audit19');
const find19 = (selector, text) => [...document.querySelectorAll(selector)]
  .find(el => el.textContent.trim().includes(text));
const change19 = (input, text) => {
  type17(input,text);
  input.dispatchEvent(new Event('change',{bubbles:true}));
  input.blur();
};
async function edit19(ids,i) {
  await list18(ids,i);
  if(listKeys18[i] === 'TPE1') {
    key18('e');
    await h19.wait(()=>summaryData?.files[0]?.id===ids[i],'open for split');
  }
}
async function split19(id,key) {
  await h19.wait(()=>summaryData?.slashItems.some(x=>x.fileId===id&&x.frameId===key),'split available');
  showSplitReview();
  find19('#splitReview button','Разделить по /').click();
  await h19.wait(()=>!summaryData?.slashItems.some(x=>x.fileId===id&&x.frameId===key),'split confirmed');
}
async function reading19(reading) {
  const radio = find19('.radio-opt',reading)?.querySelector('input');
  if(!radio) throw Error('Missing reading '+reading);
  radio.click();
  await h19.wait(()=>find19('.radio-opt',reading)?.querySelector('input')?.checked,'choose '+reading);
}
async function drafts19(ids) {
  await edit19(ids,0);
  await split19(ids[0],'TPE1');
  await finish17();
  type17($('fArtist_0'),'Changed');
  renderInspector();
  if($('fArtist_0').value!=='Changed')throw Error('artist draft');

  await edit19(ids,1);
  await split19(ids[1],'TCOM');
  const composers = $('ex_'+ids[1]+'_TCOM');
  composers.closest('details').open = true;
  composers.querySelector('.mv-row button').click();
  await finish17();

  await h19.pick(ids[2]);
  await h19.open(1,ids[2]);
  await reading19('ISO-8859-1');
  await split19(ids[2],'TPE1');
  await h19.close();
  change19($('fArtist_0'),'Changed');
  await h19.open(1,ids[2]);
  await reading19('Windows-1251');
  await h19.wait(()=>summaryData.pictureIssues.some(p=>p.decision.id==='reload_split:TPE1'),'reading review');
  if(summaryData.savePlan.readyToWriteIds.length)throw Error('premature save');
  await h19.close();
  await h19.open(1,ids[2]);
  await split19(ids[2],'TPE1');
  await h19.close();
  if ($('fArtist_0').value!=='Changed' || $('fArtist_1').value!=='Тест')throw Error('reading lost a row');

  await h19.pick(ids[3]);
  key18('e');
  await h19.wait(()=>summaryData?.files[0]?.id===ids[3],'genre form');
  const genres=$('ex_'+ids[3]+'_TCON');
  genres.closest('details').open=true;
  change19(genres.querySelectorAll('input')[1],'Second');
  await h19.wait(()=>$('ex_'+ids[3]+'_TCON_i_1')?.value==='Second','second row');
  type17($('ex_'+ids[3]+'_TCON_i_0'),'First');
  key18('s');
  await finish17();

  await h19.pick(ids[4]);
  key18('e');
  await h19.wait(()=>summaryData?.files[0]?.id===ids[4],'last composer');
  await split19(ids[4],'TCOM');
  const other=$('ex_'+ids[4]+'_TCOM');
  other.closest('details').open=true;
  change19(other.querySelector('input'),'Draft');
  await finish17();
  const externalIds = [ids[0],ids[1],ids[3],ids[4]];
  await h19.pick(externalIds[0]);
  for(const id of externalIds.slice(1)) {
    document.querySelector('.vrow[data-id="'+id+'"]').dispatchEvent(
      new MouseEvent('mousedown',{bubbles:true,metaKey:true}));
    await h19.wait(()=>state.selectedIds.includes(id),'extend selection');
  }
  h19.report('drafts19',{});
}
async function afterReload19(ids) {
  if($('reportModal').classList.contains('on'))handleGlobalEscape();
  find19('#inspBody button','Перечитать и применить правки').click();
  await h19.wait(()=>!state.inspector.anyExternallyModified,'reload finished');
  await select17(ids);
  await h19.open(5);
  const order = summaryData.pictureIssues.find(p=>p.decision.id==='list_rows:TCON');
  if(!order?.decision.reason.includes('Different | First | Second'))throw Error('wrong preview');
  find19('#sumBody button','Добавить введённые значения').click();
  await h19.wait(()=>summaryData.savePlan.readyToWriteIds.length===4,'four ready');
  h19.save();
}
async function reopened19(ids) {
  if($('reportModal').classList.contains('on')) handleGlobalEscape();
  for(const [i,key,expected] of [[0,'TPE1','Changed|Two'],[1,'TCOM','Two'],[2,'TPE1','Changed|Тест'],
      [3,'TCON','Different|First|Second'],[4,'TCOM','New / Other']]){
    await h19.pick(ids[i]);
    let container = $('singleArtistsList');
    if(key!=='TPE1'){
      key18('e');
      await h19.wait(()=>summaryData?.files[0]?.id===ids[i],'inspect list');
      container=$('ex_'+ids[i]+'_'+key);
    }
    if([...container.querySelectorAll('input')].map(input=>input.value).join('|')!==expected)throw Error('reimport '+i);
    if(summaryData)await finish17();
  }
  h19.report('reopened19',{});
}
