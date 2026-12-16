window.audit16 = auditReviewHelpers('Audit16');
async function inspect16(id) {
  await audit16.pick(id);
  openSelectedDiskInspector();
  await audit16.wait(() => currentInspectionId != null && $('inspectModal').classList.contains('on'), 'inspector');
}
function frame16(label) {
  const row = [...$('inspModalBody').querySelectorAll('tr')].find(tr => tr.cells[0]?.innerText.includes(label));
  if (!row) throw Error('Missing frame ' + label);
  return row;
}
function button16(row, text) {
  const button = [...row.querySelectorAll('button')].find(b => b.innerText.includes(text));
  if (!button) throw Error('Missing control ' + text);
  button.click();
}
async function langs16(ids, reopened) {
  const {wait,set,open,ready,save,report} = audit16;
  for (const [i,id] of ids.slice(0,8).entries()) {
    await audit15Inspect(id, text => {
      const broken = ['00 00 00','20 20 20','00 00 00','20 20 20','65 31 67'];
      const good = [['(und)'],['(und)'],[],['(und)','[Archive]'],[],['(XXX)','COMM','USLT'],['(rus)','(eng)'],['(und)','[Archive]']];
      if (!text.includes(reopened ? 'Changed' : 'Keep') || good[i].some(value => !text.includes(value))
          || (i < 5 && !reopened && !text.includes(broken[i]))
          || (text.includes('код языка') !== (i < 5 && !reopened))) throw Error('Language inspector '+i+' '+text);
    });
  }
  if (reopened) {
    await inspect16(ids[8]);
    button16(frame16('SYLT'),'весь синхронизированный текст');
    await wait(() => $('syltPageText').innerText.includes('[42 мс] START-A Привет! 🎵'), 'Reader first');
    while (!$('syltPageNext').disabled) {
      const text = $('syltPageText').innerText;
      $('syltPageNext').click();
      await wait(() => $('syltPageText').innerText !== text && !$('syltPageText').innerText.includes('Загрузка'), 'Reader next');
    }
    if (!$('syltPageText').innerText.includes('[99 мс] END-A')) throw Error('Reader last');
    report('reader16Ready',{});
    return;
  }
  send({cmd:'select',ids:ids.slice(0,8)});
  await wait(() => state.selectedIds.length === 8 && $('bf_album'), 'group edit');
  set('bf_album','Changed');
  await settleFormTest();
  $('btnFinishBatch').click();
  await wait(() => $('btnFinishBatch')?.disabled, 'applied album');
  await open(8);
  if (!ids.slice(5,8).every(ready) || ids.slice(0,5).some(ready) || summaryData.unsupportedItems.length !== 5) throw Error('first save scope');
  save();
}
async function resolve16(ids) {
  const {wait,open,toggle,ready,save} = audit16;
  await wait(() => $('reportModal').classList.contains('on'), 'first report');
  handleGlobalEscape();
  await open(8);
  for (const id of ids.slice(0,5)) {
    toggle(id);
    await wait(() => ready(id), 'single exclusion');
  }
  save();
}
const err16 = 'Файл изменился – откройте инспектор заново';
async function rawError16() {
  await audit16.wait(() => $('rawSliceModal').classList.contains('on') && $('rawSliceHex').innerText === err16, 'changed raw page');
  if (rawPager.lastResult || $('btnReopenRaw').hidden || $('rawRangePill').innerText.trim()) throw Error('stale raw content');
}
async function readerChanged16(pages) {
  const {wait,report} = audit16;
  $('syltPagePrev').click();
  await wait(() => $('syltPageText').innerText === err16, 'changed SYLT');
  handleGlobalEscape();
  button16(frame16('SYLT'),'байты постранично');
  await rawError16();
  switchRawMode('logicalPayload');
  await rawError16();
  $('btnReopenRaw').click();
  await wait(() => $('inspectModal').classList.contains('on') && $('inspModalBody').innerText.includes('PRIV'), 'new PRIV');
  button16(frame16('PRIV'),'байты постранично');
  await wait(() => rawPager.lastResult?.text.includes('EXTERNAL-B'), 'new physical bytes');
  $('btnRawViewText').click();
  if (!$('rawSliceHex').innerText.includes('demo.local') || !$('rawSliceHex').innerText.includes('EXTERNAL-B')) throw Error('PRIV visible');
  handleGlobalEscape();
  closeDiskInspector();
  await inspect16(pages);
  button16(frame16('XABC'),'байты постранично');
  await wait(() => rawPager.lastResult?.hex.includes('FF 00') && rawPager.lastResult.totalLen === 131092, 'physical unsync');
  $('btnRawModeLogical').click();
  await wait(() => rawPager.lastResult?.hex.includes('FF E1'), 'logical unsync');
  $('btnRawLast').click();
  await wait(() => rawPager.lastResult?.text.endsWith('Z'), 'logical last byte');
  if (rawPager.lastResult.totalLen !== 131077) throw Error('logical length');
  report('pages16Ready',{});
}
async function late16() {
  $('btnRawPrev').click();
  await rawError16();
  $('btnReopenRaw').click();
  await audit16.wait(() => currentInspectionId != null && $('inspectModal').classList.contains('on'), 'new instance');
  button16(frame16('XABC'),'байты постранично');
  await audit16.wait(() => rawPager.lastResult?.mode === 'rawDiskBytes', 'new page');
  $('btnRawLast').click();
  await audit16.wait(() => rawPager.lastResult?.text.endsWith('Y'), 'new physical last byte');
  audit16.report('pages16Done', {});
}
