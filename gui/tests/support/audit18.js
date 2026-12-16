const key18 = key => document.dispatchEvent(new KeyboardEvent('keydown',{key,metaKey:true,bubbles:true,cancelable:true}));
const h18 = auditReviewHelpers('Audit18');
const listKeys18 = ['TPE1','TCOM','TCON','TPE1'];
async function list18(ids,i) {
  if ($('reportModal').classList.contains('on')) handleGlobalEscape();
  await h18.pick(ids[i]);
  if (listKeys18[i]==='TPE1') return $('singleArtistsList');
  key18('e');
  await h18.wait(()=>summaryData?.files[0]?.id===ids[i],'extras');
  const box=$('ex_'+ids[i]+'_'+listKeys18[i]);
  if (!box) throw Error('Missing list '+i);
  box.closest('details').open=true;
  return box;
}
async function undo18(box) {
  const add = [...box.parentElement.querySelectorAll('button')].find(b=>b.textContent==='+ Значение');
  const id=box.id;
  const count=box.querySelectorAll('input').length;
  add.click();
  await waitFormTest(() => $(id).querySelectorAll('input').length === count+1, 'added row');
  const buttons=$(id).querySelectorAll('.mv-row button');
  if ($(id).querySelectorAll('input').length!==count+1) throw Error('add');
  buttons[buttons.length-1].click();
  await waitFormTest(() => $(id).querySelectorAll('input').length === count, 'removed row');
  if ($(id).querySelectorAll('input').length!==count) throw Error('undo');
}
async function lists18(ids) {
  for (let i=0;i<4;i++) {
    const box=await list18(ids,i);
    await undo18(box);
    await undo18($(box.id));
    if(summaryData)await finish17();
  }
  h18.report('noop18',{});
}
async function edits18(ids) {
  for(let i=0;i<3;i++) {
    const box=await list18(ids,i);
    const id=box.id;
    const el=[...box.querySelectorAll('input')].at(-1);
    type17(el,'Changed');
    if(i===1) {
      el.dispatchEvent(new Event('change',{bubbles:true}));
      el.blur();
    }
    if(summaryData) {
      renderSummaryModal();
      if([...$(id).querySelectorAll('input')].at(-1).value!=='Changed')throw Error('rerender');
      if(i===2)key18('s');
      await finish17();
    } else {
      renderInspector();
      if([...$(id).querySelectorAll('input')].at(-1).value!=='Changed')throw Error('artist rerender');
    }
  }
  await select17(ids);
  await h18.open(4);
  if(summaryData.savePlan.readyToWriteIds.length!==3 || summaryData.savePlan.notReadyIds.length!==1)throw Error('plan');
  h18.save();
}
async function reopen18(ids) {
  for(let i=0;i<3;i++) {
    const box=await list18(ids,i);
    if([...box.querySelectorAll('input')].at(-1).value!=='Changed')throw Error('reimport');
    if(summaryData)await finish17();
  }
  h18.report('reopened18',{});
}
