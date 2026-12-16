// The same batch controls on fresh fixtures, with form commands reaching the core.
async function checkBatch21(ids) {
  const checks = [];
  const mode = () => formFieldTest('artists').mode;
  const active = () => $('bseg_artists').querySelector('.active')?.textContent;
  const keep = () => mode() === 'keep' && active() === 'Не менять';
  const pick = async (a, b) => {
    selectRows([ids[a], ids[b]]);
    await waitFormTest(() => !pendingSelection && state.selectedIds[0] === ids[a]
      && state.selectedIds[1] === ids[b], 'batch21 pair');
  };
  const list = () => [...$('batchArtistsList').querySelectorAll('.mv-row input')];
  const add = async () => {
    const n = list().length;
    $('addBatchArtist').click();
    await waitFormTest(() => list().length === n + 1, 'batch21 added row');
  };
  const remove = async (i = -1) => {
    const n = list().length;
    list().at(i).parentElement.querySelector('button').click();
    await waitFormTest(() => list().length === n - 1, 'batch21 removed row');
  };
  const setMode = async (label, expected) => {
    button20($('bseg_artists'), label).click();
    await waitFormTest(() => mode() === expected && active() === label, 'batch21 '+label);
  };
  const ready = () => state.inspector.savePlan.readyToWriteIds.length;
  const unchanged = () => !state.selectedIds.some(id=>state.rows.find(r=>r.id===id).modified);
  const values = () => list().map(input=>readEditorText(input));
  const check = (name, ok) => checks.push({name, ok, mode:mode(), active:active()});
  const saveUnchanged = async blocked => {
    key18('s');
    await waitFormTest(() => blocked ? summaryData?.forSave : $('reportModal').classList.contains('on')
      || $('toasts').textContent.includes('Без изменений'), 'batch21 unchanged save');
    if (summaryData?.forSave) {
      handleGlobalEscape();
      await waitFormTest(() => !summaryData, 'batch21 save summary closed');
    }
    if ($('reportModal').classList.contains('on')) handleGlobalEscape();
  };

  for (const [name,a,b] of [['plain',0,1],['legacy',2,3],['conflict',4,5],['draft',6,7],
    ['mixed',15,16],['empty',10,11]]) {
    await pick(a,b);
    const before = values();
    await add();
    await remove();
    const noEdit = keep() && unchanged() && String(values()) === String(before);
    if (name === 'plain' || name === 'conflict') {
      await saveUnchanged(state.inspector.savePlan.notReadyIds.length > 0);
    }
    if (name === 'legacy') {
      key18('e');
      await waitFormTest(() => summaryData?.files[0]?.id === ids[a], 'batch21 metadata');
      check(name, noEdit && summaryData.savePlan.notReadyIds.length === 1);
      await finish17();
    } else check(name, noEdit);
  }

  await pick(8,9);
  await add();
  check('unfilled', keep() && unchanged() && list().at(-1).value === '');
  await saveUnchanged(false);
  await add();
  await remove(-2);
  await remove();
  check('twoBlanks', keep() && unchanged() && list().length === 2);
  await add();
  renderInspector();
  await remove();
  check('redraw', keep() && unchanged());

  type17($('bf_album'),'Edited');
  await add();
  await remove();
  check('other', keep() && ready() === 2 && formTextTest('album') === 'Edited'
    && String(values()) === 'Alpha,Beta');
  key18('s');
  await waitFormTest(unchanged, 'batch21 album saved');
  if ($('reportModal').classList.contains('on')) handleGlobalEscape();

  type17(list()[0],'Manual');
  await add();
  await remove();
  check('existingDraft', mode() === 'replace' && active() === 'Заменить' && ready() === 2
    && String(values()) === 'Manual,Beta');
  await setMode('Не менять','keep');
  await setMode('Заменить','replace');
  await add();
  await remove();
  check('explicit', mode() === 'replace' && active() === 'Заменить' && !unchanged()
    && String(values()) === 'Alpha,Beta');
  await setMode('Не менять','keep');
  await remove(0);
  check('removeExisting', mode() === 'replace' && active() === 'Заменить' && ready() === 2
    && String(values()) === 'Beta');
  await setMode('Не менять','keep');

  await add();
  $('bseg_artists').children[0].click();
  await waitFormTest(() => list().length === 2, 'batch21 reset temporary row');
  check('reset', keep() && unchanged());
  await setMode('Очистить','clear');
  check('clear', mode() === 'clear' && active() === 'Очистить' && ready() === 2
    && list().every(input=>input.disabled && input.value === ''));
  await setMode('Не менять','keep');

  await add();
  type17(list().at(-1),'New');
  await settleFormTest();
  check('newValue', mode() === 'replace' && active() === 'Заменить' && ready() === 2
    && String(values()) === 'Alpha,Beta,New');
  key18('s');
  await waitFormTest(unchanged, 'batch21 artists saved');
  if ($('reportModal').classList.contains('on')) handleGlobalEscape();
  return checks;
}
