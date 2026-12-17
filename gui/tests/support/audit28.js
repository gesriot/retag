const h28 = auditReviewHelpers('Audit28');

async function audit28([date, frontA, frontB]) {
  const button = label => [...$('inspBody').querySelectorAll('button')]
    .find(b => b.textContent.trim() === label && !b.disabled);
  await pick24([date]);
  await h28.wait(() => formTextTest('year') === '2020', 'original leap year');
  insert26('fYear', '2021');
  await h28.wait(() => button('Оставить только год (2021)'), 'keep-year button');
  button('Оставить только год (2021)').click();
  await h28.wait(() => !button('Оставить только год (2021)'), 'year-only draft');
  await save27('Сохранено: 1');
  await h28.wait(() => formTextTest('year') === '2021'
    && state.inspector.single?.fullDate == null, 'year after reread');

  await pick24([frontA, frontB]);
  await h28.wait(() => state.inspector.multi?.frontCoverSummary === 'Одинаковая обложка у всех выбранных'
    && button('Удалить у всех'), 'front covers present');
  button('Удалить у всех').click();
  await h28.wait(() => state.inspector.multi?.frontCoverSummary === 'Нет передней обложки', 'cover removal draft');
  await save27('Сохранено: 2');
  for (const id of [frontA, frontB]) {
    await pick24([id]);
    await h28.wait(() => state.inspector.single?.id === id
      && $('inspBody').querySelector('.cover-meta')?.textContent.includes('Передняя обложка отсутствует'),
      'front cover absent after reread');
  }
  h28.report('audit28', { saved: 3 });
}
