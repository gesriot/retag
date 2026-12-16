const h21 = auditReviewHelpers('Audit21');
const batchInputs21 = () => inputs20($('batchArtistsList'));
async function add21() {
  const before = batchInputs21().length;
  $('addBatchArtist').click();
  await waitFormTest(() => batchInputs21().length === before + 1, 'artist row added');
}
async function dropLast21() {
  const before = batchInputs21().length;
  batchInputs21().at(-1).parentElement.querySelector('button').click();
  await waitFormTest(() => batchInputs21().length === before - 1, 'artist row removed');
}
const checkKeep21 = () => {
  if ($('bseg_artists').querySelector('.active')?.textContent !== 'Не менять' ||
      !$('btnFinishBatch').disabled || $('bwarn_artists').style.display !== 'none') {
    throw Error('Temporary rows staged a list replacement');
  }
};
async function stageDrafts21(ids) {
  for (const i of [6,7]) {
    await h21.pick(ids[i]);
    type17($('fArtist_1'),i === 6 ? 'Draft-G' : 'Draft-H');
  }
  await select17(ids.slice(6,8));
  h21.report('drafts21',{});
}

async function roundTrip21(id,inputId,field,interim,original,debounced=true) {
  await h21.pick(id);
  const input = () => $(inputId);
  if (input().value !== original) throw Error('Unexpected starting value ' + inputId);
  type17(input(),interim);
  if (debounced) await h21.wait(() => formTextTest(field) === interim,'intermediate ' + field);
  type17(input(),original);
  if (debounced) input().dispatchEvent(new KeyboardEvent('keydown',{key:'Tab',bubbles:true}));
  input().blur();
  if (debounced) await h21.wait(() => formTextTest(field) === original,'restored ' + field);
}

async function edit21(ids) {
  if ($('reportModal').classList.contains('on')) handleGlobalEscape();
  button20($('inspBody'),'Перечитать и применить правки').click();
  await h21.wait(() => !state.inspector.anyExternallyModified,'reload duplicate artists');
  for (const start of [0,2,4,6]) {
    await select17(ids.slice(start,start+2));
    await add21();
    const temporary = batchInputs21().at(-1);
    if (document.activeElement !== temporary) throw Error('New artist input did not receive focus');
    renderInspector();
    if (document.activeElement !== batchInputs21().at(-1)) throw Error('Redraw lost focus');
    if (start === 0) {
      type17(batchInputs21().at(-1),'Temporary');
      await add21();
      type17(batchInputs21().at(-2),'');
      await settleFormTest();
      checkKeep21();
      await dropLast21();
    }
    await dropLast21();
    checkKeep21();
    if (start === 0) {
      $('menuBtn').click();
      closeAppMenu();
      key18('e');
      await h21.wait(() => summaryData?.files.length === 2,'additional metadata for no-op');
      if (summaryData.savePlan.unchangedIds.length !== 2) throw Error('Menu flushed an unchanged list');
    } else {
      key18('e');
      await h21.wait(() => summaryData?.files[0]?.id === ids[start],'decision summary');
      const wanted = start === 6 ? 2 : 1;
      if (summaryData.savePlan.notReadyIds.length !== wanted) throw Error('Lost original questions ' + start);
      if (start === 6 && ![6,7].every(i => issue20(ids[i],'list_rows:TPE1')?.decision.reason.includes(i === 6 ? 'Draft-G' : 'Draft-H'))) {
        throw Error('Lost an individual draft');
      }
    }
    await finish17();
  }
  await select17(ids.slice(8,10));
  await add21();
  type17(batchInputs21().at(-1),'New');
  await select17([ids[10]]);
  await roundTrip21(ids[10],'fTitle','title','One / Twox','One / Two');
  await roundTrip21(ids[11],'fAlbum','album','One / Twox','One / Two',false);
  await roundTrip21(ids[12],'fTitle','title','Guardx','Guard');
  await roundTrip21(ids[13],'fTrack','track','003/0123','003/012');
  await roundTrip21(ids[14],'fDisc','disc','02/045','02/04',false);
  await roundTrip21(ids[15],'fYear','year','20201','2020');
  if (state.unsavedCount !== 4) throw Error('False draft after returning the year');
  await h21.pick(ids[16]);
  type17($('fArtist_0'),'Leftx');
  await h21.wait(() => formTextTest('artists') === 'Leftx','sent row edit');
  type17($('fArtist_0'),'Left');
  await h21.pick(ids[17]);
  type17($('fTitle'),'Changed');
  await roundTrip21(ids[18],'fTitle','title','One / Twox','One / Two');
  type17($('fAlbum'),'Changed');
  await select17(ids);
  await h21.open(19);
  const plan = summaryData.savePlan;
  if (JSON.stringify(plan.readyToWriteIds) !== JSON.stringify([8,9,17,18].map(i => ids[i])) ||
      plan.unchangedIds.length !== 11 || plan.notReadyIds.length !== 4 || state.unsavedCount !== 6) {
    throw Error('Wrong first save plan: ' + JSON.stringify(plan));
  }
  h21.report('firstPlan21',{});
}

async function resolve21(ids) {
  if ($('reportModal').classList.contains('on')) handleGlobalEscape();
  await h21.pick(ids[15]);
  requestRemoveSelected();
  await h21.wait(() => state.totalFiles === 18 || $('unsavedModal').classList.contains('on'),'remove returned year');
  if (state.totalFiles !== 18) throw Error('Returned year triggered an unsaved dialog');
  await select17(ids.slice(2,8));
  $('inspectorReview').click();
  await h21.wait(() => summaryData?.files.length === 6,'remaining questions');
  const radio = text => [...$('sumBody').querySelectorAll('.radio-opt')]
    .find(element => element.textContent.includes(text))?.querySelector('input');
  radio('Windows-1251').click();
  await h21.wait(() => summaryData.savePlan.readyToWriteIds.includes(ids[2]),'legacy confirmed');
  radio('Beta').click();
  await h21.wait(() => summaryData.savePlan.readyToWriteIds.includes(ids[4]),'source confirmed');
  for (const i of [6,7]) {
    button20(banner20(issue20(ids[i],'list_rows:TPE1')),'Добавить введённые значения').click();
    await h21.wait(() => summaryData.savePlan.readyToWriteIds.includes(ids[i]),'restored row');
  }
  await finish17();
  requestRemoveSelected();
  await h21.wait(() => $('unsavedModal').classList.contains('on'),'save before removing real drafts');
  unsavedSave();
}

async function reopened21(ids) {
  for (const [i,expected] of [[2,'Тест|Old'],[4,'Beta'],[6,'Old|Extra|Old|Draft-G'],[7,'Old|Extra|Old|Draft-H'],[8,'Alpha|Beta|New']]) {
    await h21.pick(ids[i]);
    if (formFieldTest('artists').slots.map(slot=>slot.text).join('|') !== expected || state.inspector.single.decisionCount) throw Error('Reimported list ' + i);
  }
  await h21.pick(ids[18]);
  if ($('fTitle').value !== 'One / Two' || $('fAlbum').value !== 'Changed') throw Error('Reimported title and album');
  h21.report('reopened21',{});
}
