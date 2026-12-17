// Real WebKit input, the shared shortcut handler and the Rust workspace behind IPC.
const h26 = auditReviewHelpers('Audit26');

function insert26(id, text) {
  const input = $(id);
  input.focus();
  input.select();
  if (!document.execCommand('insertText', false, text)) throw Error('Insert '+id);
}

function erase26(id) {
  const input = $(id);
  input.focus();
  input.select();
  if (!document.execCommand('delete') || input.value !== '') throw Error('Erase '+id);
}

async function formShots26(kind) {
  if (!window.captureForm26) return;
  $('toasts').replaceChildren();
  $('btnFinishBatch').scrollIntoView({block:'nearest'});
  const style = document.createElement('style');
  style.textContent = '* { transition: none !important; }';
  document.head.appendChild(style);
  try {
    for (const dark of [false,true]) {
      h26.report('formAppearance26',{dark});
      await h26.wait(() => window.formAppearance26 === dark
        && matchMedia('(prefers-color-scheme: dark)').matches === dark, 'form theme');
      await new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)));
      const name = kind + (dark ? '-dark' : '-light');
      h26.report('formShot26',{name});
      await h26.wait(() => window.formShot26 === name, 'screenshot '+name);
    }
  } finally {
    style.remove();
  }
}

async function audit26(ids) {
  const [a,b,c,d,e,f] = ids;
  const albumWarning = () => $('bwarn_album').style.display !== 'none';
  const unchangedSave = async () => {
    const lastToast = $('toasts').lastElementChild;
    key18('s');
    await h26.wait(() => $('reportModal').classList.contains('on')
      || ($('toasts').lastElementChild !== lastToast
        && $('toasts').lastElementChild?.textContent.includes('Без изменений')),'unchanged save');
    if ($('reportModal').classList.contains('on')) handleGlobalEscape();
  };

  await pick24([e,f]);
  await input22($('bf_artist_0'));
  await h26.wait(() => formTextTest('artists') === 'Alpha1', 'artist input applied');
  await erase22($('bf_artist_0'));
  document.dispatchEvent(new KeyboardEvent('keydown',{key:'Tab',bubbles:true}));
  key18('s');
  await h26.wait(() => summaryData?.forSave && summaryData.files[0].id === e, 'artist conflict kept');
  if (summaryData.savePlan.readyToWriteIds.length || summaryData.savePlan.notReadyIds.length !== 1
    || summaryData.savePlan.unchangedIds[0] !== f) throw Error('Artist undo would write a file');
  handleGlobalEscape();
  await h26.wait(() => !summaryData, 'artist conflict summary closed');

  await pick24([a,b]);
  erase26('bf_album');
  await unchangedSave();
  await h26.wait(() => albumWarning(), 'blank common album warning');
  if (formFieldTest('album').mode !== 'replace' || $('btnFinishBatch').disabled
    || state.inspector.savePlan.unchangedIds.length !== 2) throw Error('Blank album altered the save plan');
  await formShots26('warning');
  $('bseg_album').children[0].click();
  await h26.wait(() => formFieldTest('album').mode === 'keep' && !albumWarning(), 'keep album');

  const disc = () => $('bf_disc');
  if (disc().placeholder !== 'Разные значения') throw Error('Expected mixed disc numbers');
  insert26('bf_disc','3');
  await h26.wait(() => formTextTest('disc') === '3', 'mixed replacement applied');
  erase26('bf_disc');
  await h26.wait(() => formFieldTest('disc').mode === 'keep', 'mixed field no longer edited');
  if ($('bwarn_disc').style.display !== 'none' || disc().placeholder !== 'Разные значения'
    || !$('btnFinishBatch').disabled) throw Error('Mixed undo left a warning');

  await pick24([c,d]);
  if ($('btnFinishBatch').textContent !== 'Готово' || !$('btnFinishBatch').disabled) {
    throw Error('Expected disabled Done before editing');
  }
  insert26('bf_album','New');
  await h26.wait(() => !$('btnFinishBatch').disabled, 'Done enabled by input');
  await formShots26('done');
  $('btnFinishBatch').click();
  await h26.wait(() => $('btnFinishBatch').disabled && formFieldTest('album').mode === 'keep','Done closes sessions');
  if (formTextTest('album') !== 'New' || state.inspector.savePlan.readyToWriteIds.length !== 2) {
    throw Error('Done discarded the drafts');
  }

  await pick24([a]);
  insert26('fAlbum','Only A');
  click22(b);
  await unchangedSave();
  await h26.wait(() => !pendingSelection && state.inspector.single?.id === b,'B selected');
  if (formTextTest('album') !== 'Album' || state.rows.find(row=>row.id===b).modified
    || !state.rows.find(row=>row.id===a).modified) throw Error('Rapid selection sent input to the wrong file');
  h26.report('audit26',{checks:5});
}
