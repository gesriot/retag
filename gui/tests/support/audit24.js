// Keep the original rows intact, including hidden per-file decisions.
const h24 = auditReviewHelpers('Audit24');
async function pick24(ids) {
  await h24.wait(()=>ids.every(id=>state.rows.some(r=>r.id===id)),'loaded '+ids);
  selectRows(ids);
  await h24.wait(()=>!pendingSelection && state.selectedIds.join()===ids.join(),'selected '+ids);
}
async function back24(row) {
  const old = batchInputs21()[row].value;
  await input22(batchInputs21()[row]);
  await erase22(batchInputs21()[row]);
  await settleFormTest();
  if (batchInputs21()[row].value !== old) throw Error('Did not actually restore the displayed value');
  return $('bseg_artists').querySelector('.active')?.textContent === 'Не менять'
    && $('btnFinishBatch').disabled && $('bwarn_artists').style.display === 'none';
}

async function probe24(ids) {
  if ($('reportModal').classList.contains('on')) handleGlobalEscape();
  const controls=[];
  for (let i=0;i<26;i+=2) {
    if (i===8) {
      for (const j of [0,1]) {
        await pick24([ids[i+j]]);
        replace23($('fArtist_'+j),'New');
      }
      continue;
    }
    await pick24(ids.slice(i,i+2));
    if (i===4 || i===6 || i===16) {
      await add21();
      if (i===16) await dropLast21();
      else type17(batchInputs21().at(-1), i===4?' New ':'New');
    } else if (i===12) {
      batchInputs21()[0].parentElement.querySelector('button').click();
    } else if (i===18) {
      type17(batchInputs21()[0],' Cafe\u0301 ');
    } else if (i===20 || i===22) {
      controls.push({i,ok:await back24(1)});
    } else {
      replace23(batchInputs21()[i===0?0:i===14?2:1],'New');
    }
    if (i===0) selectRows(ids.slice(2,4)); // The pending row must reach the old pair.
    else if (![16,20,22].includes(i)) {
      await settleFormTest();
      if ($('btnFinishBatch').disabled) throw Error('Genuine edit ignored '+i);
      $('btnFinishBatch').click();
      await waitFormTest(() => $('btnFinishBatch').disabled, 'finished batch '+i);
    }
  }
  $('btnSelectAll').click();
  await h24.wait(()=>state.selectedIds.length===ids.length,'all samples');
  const checks=ids.map((id,i)=>{
    const changed=!!state.rows.find(r=>r.id===id).modified;
    return {name:String.fromCharCode(65+i),changed,ok:changed!==[16,17,20,21,22,23].includes(i)};
  });
  h24.report('ready24',{checks:checks.concat(controls)});
}

async function risk24(ids) {
  if ($('reportModal').classList.contains('on')) handleGlobalEscape();
  button20($('inspBody'),'Перечитать и применить правки').click();
  await h24.wait(()=>!state.inspector.anyExternallyModified,'reload duplicate artists');
  const checks=[];
  for (const i of [0,2,4,6]) {
    await pick24(ids.slice(i,i+2));
    const keep=await back24([2,1,0,0][i/2]);
    key18('e');
    await h24.wait(()=>summaryData?.files[0]?.id===ids[i],'decision summary');
    const plan=summaryData.savePlan;
    const drafts=i!==6 || [6,7].every(j=>issue20(ids[j],'list_rows:TPE1')?.decision.reason.includes(j===6?'Draft-G':'Draft-H'));
    const blocked=plan.notReadyIds.length, stable=plan.unchangedIds.length;
    const expected=[0,1,1,2][i/2];
    checks.push({i,keep,drafts,blocked,stable,ok:keep && drafts && blocked===expected && stable===2-expected});
    await finish17();
  }
  checks.push(...await fields24(ids.slice(8)));
  await scope24(ids);
  h24.report('risk24',{checks});
}

async function scope24(ids) {
  const a=ids.slice(0,2), b=ids.slice(4,6), c=ids.slice(6,8);
  const selection=group=>!pendingSelection && String(state.selectedIds)===String(group);
  const summary=group=>String(summaryData?.files.map(file=>file.id))===String(group);
  for (const wait of [false,true]) {
    await pick24(a);
    const original=batchInputs21()[2].value;
    const first=batchInputs21()[0].value;
    type17(batchInputs21()[0],first+'1');
    type17(batchInputs21()[2],original+'1');
    renderInspector();
    type17(batchInputs21()[2],original);
    await settleFormTest();
    if ($('btnFinishBatch').disabled || batchInputs21()[0].value!==first+'1') {
      throw Error('Returning one row removed the other edit');
    }
    await add21();
    type17(batchInputs21().at(-1),'Temporary');
    type17(batchInputs21()[0],first);
    await settleFormTest();
    if ($('btnFinishBatch').disabled) throw Error('Returning an original row removed an addition');
    await dropLast21();
    if (!$('btnFinishBatch').disabled) throw Error('Returning both edits left the form dirty');
    selectRows(b);
    if (wait) await h24.wait(()=>selection(b),'B selected before save');
    key18('s');
    await h24.wait(()=>summary(b) && selection(b),'save for B');
    if (!summaryData.forSave || summaryData.savePlan.notReadyIds.length!==1) throw Error('Save lost the source conflict');
    handleGlobalEscape();
    await h24.wait(()=>!summaryData,'save closed');

    await pick24(a);
    await add21();
    type17(batchInputs21().at(-1),'Temporary');
    type17(batchInputs21()[2],original+'1');
    await dropLast21();
    type17(batchInputs21()[2],original);
    await settleFormTest();
    if (!$('btnFinishBatch').disabled) throw Error('Removing an addition first left the form dirty');
    selectRows(b);
    if (wait) await h24.wait(()=>selection(b),'intermediate selection');
    selectRows(c);
    if (wait) await h24.wait(()=>selection(c),'C selected before extras');
    key18('e');
    await h24.wait(()=>summary(c) && selection(c),'extras for C');
    if (summaryData.forSave || !c.every(id=>issue20(id,'list_rows:TPE1'))) throw Error('Extras lost the old drafts');
    await finish17();
  }
  h24.report('scope24',{passes:4});
}
async function fields24(ids) {
  const checks=[];
  for (const [i,field,old] of [[0,'album','Alpha'],[2,'year',''],[4,'disc','1/3'],[6,'album','Alpha']]) {
    await pick24(ids.slice(i,i+2));
    const input=()=>$('bf_'+field);
    if (input().value!==old) throw Error('Unexpected value '+field+' '+input().value);
    await input22(input());
    await erase22(input());
    await settleFormTest();
    if (input().value!==old) throw Error('Value not restored '+field);
    const keep=$('bseg_'+field).querySelector('.active')?.textContent==='Не менять' && $('btnFinishBatch').disabled;
    key18('e');
    await h24.wait(()=>summaryData?.files[0]?.id===ids[i],'plan '+field);
    const plan=summaryData.savePlan, blocked=plan.notReadyIds.length, stable=plan.unchangedIds.length;
    const expected=i===6 ? 0 : 1;
    checks.push({i,field,keep,blocked,stable,ok:keep && blocked===expected && stable===2-expected});
    await finish17();
  }
  return checks;
}
