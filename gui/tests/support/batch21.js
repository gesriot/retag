// Additional UI assertions in the existing isolated WKWebView.
// Use a pair of real selected test files and substitute only the displayed artist DTO.
// Observe outbound commands synchronously before they reach the workspace.
async function checkBatch21(ids) {
  const pair = ids.slice(0,2);
  await select17(pair);
  await h20.wait(() => state.inspector?.mode === 'multi' && $('batchArtistsList'),'batch form');
  const m=state.inspector.multi, original=m.artists, post=send;
  const originalTargets=m.artistTargets;
  const targets=pair.map(id=>({id,token:'batch21-'+id}));
  const originalOpen = pendingMetadataOpen;
  let outgoing=[], current, tests=[];
  const start=(name,values=['Alpha','Beta'])=>{
    // The intercepted IPC gets no open acknowledgement between independent cases.
    pendingMetadataOpen = originalOpen;
    current=name;
    m.artists=values===null ? {mixed:true,common:null} : {mixed:false,common:values};
    m.artistTargets=values===null ? null : targets;
    batchSelectionKey='';
    renderInspector();
    outgoing=[];
  };
  const add=()=>button20($('inspBody'),'+ Значение').click();
  const box=()=>$('batchArtistsList');
  const remove=(i=-1)=>[...box().querySelectorAll('.mv-row button')].at(i).click();
  const type=(s,i=-1)=>type17(inputs20(box()).at(i),s);
  const finish=(expected,way='flush')=>{
    const mode=batchState.artists.mode;
    const intended=expected?.action || 'keep';
    const active=$('bseg_artists').querySelector('.active')?.textContent;
    const correctLabel={keep:'Не менять',replace:'Заменить',clear:'Очистить'}[intended];
    if (way==='save') key18('s');
    else if(way==='extras') key18('e');
    else flushAllPendingEdits();
    const messages=outgoing.filter(x=>x.cmd==='applyBatchArtistRows'||x.cmd==='applyBatch'&&x.field==='artists');
    let ok=mode===intended && active===correctLabel;
    if (expected==null) ok=ok && !messages.length;
    else if (messages.length===1 && expected.changes) {
      const {cmd, targets: sentTargets, changes, additions}=messages[0];
      ok=ok && cmd==='applyBatchArtistRows' && JSON.stringify(sentTargets)===JSON.stringify(targets) &&
        JSON.stringify(changes)===JSON.stringify(expected.changes) &&
        JSON.stringify(additions.map(row=>row.value))===JSON.stringify(expected.additions||[]);
    } else ok=ok && messages.length===1 && messages[0].action===intended &&
        JSON.stringify(messages[0].ids)===JSON.stringify(pair) &&
        JSON.stringify(messages[0].values)===JSON.stringify(expected.values);
    if(way==='save')ok=ok && outgoing.some(x=>x.cmd==='startSave');
    if(way==='extras')ok=ok && outgoing.some(x=>x.cmd==='openSummary');
    if(current==='other')ok=ok && outgoing.some(x=>x.cmd==='applyBatch'&&x.field==='album'&&x.value==='Edited');
    tests.push({name:current,ok,mode,active,outgoing});
  };
  try {
    send=obj=>outgoing.push(JSON.parse(JSON.stringify(obj)));
    start('plain',['  Cafe\u0301  ','','Old']);add();remove();finish(null,'save');
    start('legacy',['Òåñò','Old']);add();remove();finish(null,'extras');
    start('conflict',['Alpha']);add();remove();finish(null,'save');
    start('draft',['Old','Extra','Old']);add();remove();finish(null);
    start('unfilled');add();finish(null,'save');
    start('twoBlanks');add();add();remove(-2);remove();finish(null);
    start('redraw');add();renderInspector();remove();finish(null);
    start('mixed',null);add();remove();finish(null);
    start('empty',[]);add();remove();finish(null);
    start('other');type17($('bf_album'),'Edited');add();remove();finish(null,'save');
    start('existingDraft');type('Manual',0);add();remove();finish({action:'replace',changes:[{index:0,value:'Manual'}]});
    start('explicit');button20($('bseg_artists'),'Заменить').click();add();remove();finish({action:'replace',values:['Alpha','Beta']});
    start('newValue');add();type('New');finish({action:'replace',changes:[],additions:['New']},'save');
    start('removeExisting');remove(0);finish({action:'replace',changes:[{index:0,value:null}]});
    start('reset');add();button20($('bseg_artists'),'Не менять').click();finish(null);
    start('clear');button20($('bseg_artists'),'Очистить').click();finish({action:'clear'});
  } finally {
    send=post;
    pendingMetadataOpen = originalOpen;
    m.artists=original;
    m.artistTargets=originalTargets;
    batchSelectionKey='';
    renderInspector();
  }
  return tests;
}
