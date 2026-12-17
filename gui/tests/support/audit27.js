const h27 = auditReviewHelpers('Audit27');

async function save27(message) {
  const previous = $('toasts').lastElementChild;
  key18('s');
  await h27.wait(() => $('toasts').lastElementChild !== previous
    && $('toasts').lastElementChild?.textContent.includes(message), 'save report: ' + message);
}

function removeLast27(box) {
  const rows = [...box.querySelectorAll('.mv-row')];
  if (rows.map(row => row.querySelector('input').value).join('|') !== '  Café  ||Old') {
    throw Error('Unexpected list before removal: ' + box.id);
  }
  const remove = rows.at(-1).querySelector('button');
  if (!remove || remove.disabled) throw Error('Last row cannot be removed: ' + box.id);
  remove.click();
}

async function audit27(ids) {
  const [a,b,artists,composer] = ids;
  const reset = () => $('btnResetBatch');
  const done = () => $('btnFinishBatch');
  await pick24([a,b]);
  if (reset().textContent !== 'Сбросить форму' || !reset().disabled || !done().disabled) {
    throw Error('Expected disabled form actions before editing');
  }
  insert26('bf_album','New');
  $('bseg_disc').children[2].click(); // Flush the album input through the shared send path.
  await h27.wait(() => formFieldTest('album').mode === 'replace'
    && formFieldTest('disc').mode === 'clear', 'edited album and cleared disc');
  if (reset().disabled || done().disabled) throw Error('Expected enabled form actions');
  await formShots26('reset');
  reset().click();
  await h27.wait(() => reset().disabled && done().disabled, 'reset form rendered');
  for (const [field, expected] of [['album','Album'],['disc','1/3']]) {
    if (formFieldTest(field).mode !== 'keep' || formFieldTest(field).warning
      || formTextTest(field) !== expected) throw Error('Reset did not restore '+field);
  }
  await save27('Без изменений: 2');

  await pick24([artists]);
  removeLast27($('singleArtistsList'));
  await save27('Сохранено: 1');
  await h27.wait(() => formFieldTest('artists').slots.length === 1, 'artist after reread');
  if (formTextTest('artists') !== '  Café  ') throw Error('Artist changed during save');

  await pick24([composer]);
  key18('e');
  await h27.wait(() => summaryData?.files[0]?.id === composer, 'composer editor');
  const list = () => $('ex_'+composer+'_TCOM');
  list().closest('details').open = true;
  removeLast27(list());
  await finish17();
  await save27('Сохранено: 1');
  key18('e');
  await h27.wait(() => summaryData?.files[0]?.id === composer, 'composer after reread');
  const values = [...list().querySelectorAll('.mv-row input')].map(input => input.value);
  if (values.length !== 1 || values[0] !== '  Café  ') throw Error('Composer changed during save');
  await finish17();
  h27.report('audit27',{checks:3});
}
