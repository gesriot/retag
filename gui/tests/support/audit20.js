const h20 = auditReviewHelpers('Audit20');
const keys20 = ['TCOM','TCON','TCOM','TCOM','TCON','TCOM','TPE1','TCOM','TCON'];
const button20 = (box, text) => {
  const button = control17(box,text);
  if (!button) throw Error('Missing button ' + text);
  return button;
};
const inputs20 = box => [...box.querySelectorAll('.mv-row input')];
const values20 = box => inputs20(box).map(input => input.value).join('|');
const box20 = (id,key) => $(key === 'TPE1' ? 'singleArtistsList' : `ex_${id}_${key}`);
const issue20 = (id,key) => summaryData?.pictureIssues.find(row => row.fileId === id && row.decision.id === key);
const banner20 = issue => [...$('sumBody').querySelectorAll('.banner.warn')]
  .find(banner => banner.textContent.includes(issue.fileName) && banner.textContent.includes(issue.decision.label));
const extras20 = async id => {
  await h20.pick(id);
  key18('e');
  await h20.wait(() => summaryData?.files[0]?.id === id,'⌘E for ' + id);
};
function rowInput20(input,value) {
  type17(input,value);
  if (document.activeElement !== input) throw Error('Editable row lost focus: ' + input.id);
  input.dispatchEvent(new Event('change',{bubbles:true}));
  input.blur();
}
async function drafts20(ids) {
  for (const [i,id] of ids.entries()) {
    const key = keys20[i];
    if (key === 'TPE1') await h20.pick(id);
    else await extras20(id);
    const box = () => box20(id,key);
    const showEditor = async () => {
      await h20.wait(() => box()?.closest('details'),'list editor for ' + i);
      box().closest('details').open = true;
    };
    if (i < 5) {
      button20($('sumBody'),key === 'TCON' ? '+ Жанр' : '+ Композитор').click();
      const entry = $(`newex_${id}_${key}`);
      type17(entry,'First');
      button20(entry.parentElement,'Добавить').click();
      await h20.wait(() => box() && values20(box()) === 'First','created list');
      await showEditor();
      button20(box(),'+ Значение').click();
      await showEditor();
      if (i < 4) rowInput20(inputs20(box()).at(-1),'Second');
      if (i === 2) rowInput20(inputs20(box())[0],'Manual');
    } else if (i === 5) {
      await showEditor();
      button20(box(),'Очистить').click();
      await h20.wait(() => box() && values20(box()) === '','cleared composer');
      await showEditor();
      type17(inputs20(box())[0],'First');
      key18('s');
    } else {
      if (key !== 'TPE1') await showEditor();
      type17(inputs20(box())[1],'Draft');
      if (summaryData) renderSummaryModal();
      else renderInspector();
      if (values20(box()) !== 'Old|Draft') throw Error('Draft after redraw');
    }
    if (summaryData) await finish17();
  }
  await select17(ids);
  h20.report('drafts20',{});
}
async function first20(ids) {
  if ($('reportModal').classList.contains('on')) handleGlobalEscape();
  button20($('inspBody'),'Перечитать и применить правки').click();
  await h20.wait(() => !state.inspector.anyExternallyModified,'reloaded group');
  await h20.open(9);
  if (summaryData.savePlan.notReadyIds.length !== 9) throw Error('All files need review');
  for (const [i,id] of ids.slice(0,6).entries()) {
    const key = keys20[i], issueId = 'reload_mismatch:' + key;
    let issue = issue20(id,issueId);
    if (!issue) throw Error('Missing field question: ' + i);
    if (i === 0) {
      const stale = issue.reloadReviewToken;
      const box = box20(id,key);
      box.closest('details').open = true;
      box.closest('details').parentElement.closest('details').open = true;
      rowInput20(inputs20(box)[1],'Revised');
      await h20.wait(() => issue20(id,issueId)?.reloadReviewToken !== stale,'updated field review');
      send({cmd:'resolveReloadMismatch',fileId:id,logicalKey:key,reviewToken:stale,applyAsNew:false});
      await h20.wait(() => $('toasts').textContent.includes('Решение изменилось'),'stale field review refused');
      issue = issue20(id,issueId);
      if (!issue?.decision.reason.includes('Revised') || h20.ready(id)) throw Error('Stale discard changed the draft');
    }
    let lateInput;
    if (i === 4) {
      const box = box20(id,key);
      box.closest('details').open = true;
      box.closest('details').parentElement.closest('details').open = true;
      button20(box,'+ Значение').click();
      lateInput = inputs20(box20(id,key)).at(-1);
      type17(lateInput,'Delayed');
    }
    button20(banner20(issue),i === 3 ? 'Применить правку' : 'Отбросить правку').click();
    lateInput?.dispatchEvent(new Event('change',{bubbles:true}));
    await h20.wait(() => !issue20(id,issueId),'field decision ' + i);
    if (i !== 3 && !summaryData.savePlan.unchangedIds.includes(id)) throw Error('Discarded file should be unchanged ' + i);
    if (summaryData.pictureIssues.some(row => row.fileId === id)) throw Error('Extra question after field decision ' + i);
  }
  await h20.close();
  for (const [i,id] of ids.entries()) {
    if (i < 6) continue;
    const key = keys20[i];
    if (key === 'TPE1') await h20.pick(id);
    else await extras20(id);
    const box = box20(id,key);
    if (summaryData) box.closest('details').open = true;
    const [first,middle,last] = inputs20(box);
    if (first.disabled || middle.disabled || !last.disabled || !last.parentElement.querySelector('button').disabled) {
      throw Error('Only the colliding row should be locked: ' + i);
    }
    if (i === 8) {
      const stale = issue20(id,'list_rows:' + key).reloadReviewToken;
      rowInput20(first,'New');
      await h20.wait(() => issue20(id,'list_rows:' + key)?.reloadReviewToken !== stale,'edited first genre');
      send({cmd:'resolveReloadMismatch',fileId:id,logicalKey:'list_rows:' + key,reviewToken:stale,applyAsNew:false});
    }
    button20(box20(id,key),'К вопросу').click();
    await h20.wait(() => document.activeElement.id === `listReview_${id}_${key}`,'jump to matching question');
    if (!issue20(id,'list_rows:' + key)?.decision.reason.includes('Draft')) throw Error('Missing Draft');
    if (i === 6) {
      key18('s');
      if (h20.ready(id)) throw Error('Single file can bypass review');
    }
    await finish17();
  }
  await select17(ids);
  await h20.open(9);
  const p = summaryData.savePlan;
  if (p.readyToWriteIds.length !== 1 || p.readyToWriteIds[0] !== ids[3] ||
      p.unchangedIds.length !== 5 || p.notReadyIds.length !== 3) throw Error('Wrong first save plan');
  if ([...$('sumBody').querySelectorAll('.kpi-box .num')].map(n=>n.textContent).join('|') !== '1|5|3|0') {
    throw Error('Wrong displayed counts');
  }
  for (const [i,id] of ids.entries()) {
    if (i >= 6 && !issue20(id,'list_rows:' + keys20[i])?.decision.reason.includes('Draft')) throw Error('Missing group Draft');
  }
  h20.report('beforeWrite20',{});
}
async function last20(ids) {
  if ($('reportModal').classList.contains('on')) handleGlobalEscape();
  for (const [i,id] of ids.entries()) {
    if (i < 6) continue;
    const key = keys20[i];
    await h20.pick(id);
    $('inspectorReview').click();
    await h20.wait(() => issue20(id,'list_rows:' + key),'addressed list decision');
    const issue = issue20(id,'list_rows:' + key);
    button20(banner20(issue),i === 8 ? 'Отбросить несопоставленные правки' : 'Добавить введённые значения').click();
    await h20.wait(() => !issue20(id,'list_rows:' + key),'list resolution');
    if (!summaryData.savePlan.readyToWriteIds.includes(id)) throw Error('Resolved file is not ready');
    if (i === 7) {
      const box = box20(id,key);
      box.closest('details').open = true;
      inputs20(box)[2].parentElement.querySelector('button').click();
      await h20.wait(() => values20(box20(id,key)) === 'Old|Extra|Draft','remove released composer');
    }
    await finish17();
    if (i === 6) {
      const input = inputs20(box20(id,key))[2];
      if (input.disabled) throw Error('Artist still locked');
      type17(input,'New');
    }
  }
  await select17(ids.slice(6));
  key18('s');
  await h20.wait(() => state.busySaving || $('reportModal').classList.contains('on') || summaryData?.forSave,'second save');
  if (summaryData?.forSave) h20.save();
}
async function reopened20(ids) {
  if ($('reportModal').classList.contains('on')) handleGlobalEscape();
  for (const [i,id] of ids.entries()) {
    const key = keys20[i];
    const expected = ['External','External','External','First|Second','External','',
      'Old|Extra|New|Draft','Old|Extra|Draft','New|Extra|Old'][i];
    if (key === 'TPE1') await h20.pick(id);
    else await extras20(id);
    const box = box20(id,key);
    if ((box ? values20(box) : '') !== expected) throw Error('Reimported values ' + i);
    if (summaryData?.pictureIssues.length) throw Error('Reimported decision ' + i);
    if (summaryData) await finish17();
  }
  h20.report('reopened20',{});
}
