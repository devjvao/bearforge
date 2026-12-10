// Disposable renderer fixture. No provider or OS credential store is contacted.
import { checkDesktopLayout } from './layout-checks.mjs';

const connections = [];
const calls = [];
let layoutResponses;
const workspaces = [{id:'alpha',name:'Alpha',folder:'D:/work/alpha',worktreeCount:1},
  {id:'beta',name:'Beta',folder:'D:/work/beta',worktreeCount:0}];
const rows = ['a','b','blocked'].map(id=>({id,repositoryId:id,fullName:'acme/' + id,
  cloneUrl:'https://github.com/acme/' + id + '.git',disabledReason:id === 'blocked' ? 'Already managed' : null}));
let cleanFailure = false;
let finishImport;
let cloneReview, usedCloneAccount;
let selected, pendingBatch, pendingPR, pendingReview, pendingStatus, listFailure = false;
const sourceBranch = 'codex/2-5-add-courts-to-a-venue-with-pricing';
const pullRequests = [
  {number:25,title:'Fix workspace import',targetBranch:'main',state:'open',url:'https://github.com/acme/a/pull/25'},
  {number:27,title:'Backport import',targetBranch:'release/maintenance-for-existing-workspace-imports',state:'open',url:'https://github.com/acme/a/pull/27'},
];
const browserRequests = [];
const results = [{repositoryId:'a',status:'completed'},{repositoryId:'b',status:'failed',error:'Clone interrupted'}];
window.__TAURI__ = {core:{invoke:async (command,args={}) => {
  if (layoutResponses && Object.hasOwn(layoutResponses, command)) return layoutResponses[command];
  calls.push(command);
  switch (command) {
    case 'list_workspaces': return workspaces;
    case 'choose_workspace_folder': throw Error('Could not inspect the folder (O sistema não pode encontrar o arquivo especificado. (os error 2)).');
    case 'open_workspace': return workspaces.find(row=>row.id===args.workspaceId);
    case 'workspace_status':
      if (pendingStatus) return new Promise(resolve=>{pendingStatus=resolve;});
      return {rows:[],warnings:[]};
    case 'get_bare_storage': return {kind:'verified',folder:'D:/bare'};
    case 'list_clone_operations': if (listFailure) throw Error('Could not read operation records'); return [];
    case 'list_repositories': return [{id:'api', workspaceCount:0}];
    case 'list_worktree_add_operations': return [];
    case 'review_worktree_add':
      return {token:'add-token', workspaceId:args.workspaceId, workspaceFolder:'D:/work/alpha', repositoryId:args.repositoryId,
        branch:args.branch, branchSource:'newLocal', commit:'a'.repeat(40), destination:'D:/work/alpha/api'};
    case 'cancel_worktree_add_review': return;
    case 'confirm_worktree_add':
      if (args.token !== 'add-token' || !args.requestId) throw Error('Missing reviewed worktree');
      return;
    case 'list_import_operations': return pendingBatch ? [pendingBatch] : [];
    case 'list_connections': return connections.slice();
    case 'review_repository_clone':
      cloneReview={token:'clone-token',source:args.source,sourceKind:'remote',repositoryId:args.repositoryId,
        destination:'D:/bare/' + args.repositoryId + '.git'};
      return cloneReview;
    case 'cancel_clone_review': return;
    case 'clone_https_repository': {
      if (args.token !== cloneReview.token || !args.requestId) throw Error('Missing reviewed clone');
      usedCloneAccount=args.connectionId;
      if (cloneReview.repositoryId === 'public' || args.connectionId) return {status:'cloned'};
      const accounts = connections.filter(c => new URL(c.installation).origin === new URL(cloneReview.source).origin);
      return {status:'accountRequired', accounts:accounts.map(({id,name}) => ({id,name})), message:'Choose or add a connection.'};
    }
    case 'save_connection': {
      const {token,...record}=args.input;
      if (token !== 'fixture-token' || document.querySelector('#connection-token').value !== '') throw Error('Credential was retained');
      const item={...record,id:['auth','other','enterprise'][connections.length],account:'fixture',gitRepositories:[]};
      connections.push(item); return item;
    }
    case 'authorize_repository_git': connections[0] = {...connections[0],gitRepositories:[args.repositoryUrl]}; return connections[0];
    case 'begin_repository_discovery': return String(calls.length);
    case 'cancel_repository_discovery': return;
    case 'discover_repositories': return {token:'catalog',rows};
    case 'review_repository_import':
      selected = rows.filter(row=>args.repositoryIds.includes(row.id));
      if (pendingReview) return new Promise(resolve=>{pendingReview=resolve;});
      return {token:'review',rows:selected.map(row=>({...row,destination:'D:/bare/' + row.id + '.git'}))};
    case 'cancel_import_review': case 'get_operation_progress': return null;
    case 'confirm_repository_import':
      if (args.token !== 'review' || !args.requestId) throw Error('Missing reviewed import');
      if (cleanFailure) {
        connections[0] = {...connections[0],gitRepositories:[...connections[0].gitRepositories,rows[1].cloneUrl]};
        return {id:'finished',rows:[results[1]],canResume:false};
      }
      return new Promise(resolve=>{
        finishImport = () => resolve(pendingBatch = {id:'batch',rows:results});
      });
    case 'resume_repository_import':
      if (args.id !== pendingBatch.id) throw Error('Wrong batch');
      pendingBatch = null; return {id:'batch',rows:results.map(row=>({...row,status:'completed',error:null}))};
    case 'begin_pull_request_inspection': return String(calls.length);
    case 'cancel_pull_request_inspection': return;
    case 'inspect_workspace_pull_requests':
      if (args.workspaceId !== 'alpha') throw Error('Wrong workspace');
      if (pendingPR) return new Promise(resolve=>{pendingPR = resolve;});
      return {workspaceId:'alpha',rows:[{repositoryId:'a',branch:sourceBranch,observedAt:1800000000,pullRequests,error:null},
        {repositoryId:'b',branch:null,observedAt:1800000000,pullRequests:[],error:'Checkout missing'},
        {repositoryId:'c',branch:'unpublished',observedAt:1800000000,pullRequests:[],error:null}]};
    case 'open_pull_request':
      browserRequests.push(args);
      if (browserRequests.length === 1) throw Error('Could not start your browser.');
      return;
    default: throw Error('Unexpected command ' + command);
  }
}}};
const by = id=>document.getElementById(id);
const click = id => {const element=by(id); if (!element || element.disabled || !element.checkVisibility()) throw Error('Inactive control ' + id); element.click();};
const set = (id,value,event='input')=>{by(id).value=value;by(id).dispatchEvent(new Event(event,{bubbles:true}));};
const check = (condition,message)=>{if (!condition) throw Error(message);};
async function until(test,description) {
  for (let i=0;i<150;i++) {if(test()) return; await new Promise(resolve=>setTimeout(resolve,20));}
  throw Error('Waiting for ' + description);
}
let reported = false;
async function report(message) {
  if (reported) return; reported=true; await fetch('/report',{method:'POST',body:message});
}
window.addEventListener('error',event=>{if(event.message) void report(event.message);});
window.addEventListener('unhandledrejection',event=>void report(String(event.reason)));
async function run() {
  await until(()=>by('workspace-list')?.children.length,'initial workspace cards');
  await checkDesktopLayout({by, click, until, check, useResponses:data => { layoutResponses = data; }});
  click('choose-folder');
  await until(()=>by('notice').checkVisibility(),'workspace folder notification');
  const notice = by('notice');
  const centerY = element => {
    const bounds = element.getBoundingClientRect();
    return bounds.top + bounds.height / 2;
  };
  const bannerCenter = centerY(notice.parentElement);
  for (const element of [notice, by('dismiss-notice')]) {
    check(Math.abs(centerY(element) - bannerCenter) < 1, element.id + ' is vertically centered in the notification');
  }
  click('dismiss-notice');
  check(!by('notice').checkVisibility(), 'workspace notice dismissed');
  click('show-settings');
  const scheme = getComputedStyle(document.documentElement).colorScheme;
  check(scheme.includes('dark') && !scheme.includes('light'), 'Settings uses a dark color scheme');
  const sections = by('settings-view').querySelector('[aria-label="Settings sections"]');
  check(![...sections.querySelectorAll('button')].some(button => /theme|appearance/i.test(button.textContent)), 'Settings offers a theme section');
  check(by('storage-panel').checkVisibility(), 'Settings opens bare storage');
  click('settings-operations');
  check(by('operations-panel').checkVisibility() && !by('storage-panel').checkVisibility(), 'open Operations and recovery');
  click('settings-storage');
  check(by('storage-panel').checkVisibility() && !by('operations-panel').checkVisibility(), 'return to Storage');
  click('show-repositories');
  await until(()=>!by('import-repositories').disabled,'verified storage');
  click('import-repositories'); click('import-open-connections'); click('add-connection');
  set('connection-name','Team'); set('connection-token','cleared');
  set('connection-provider','bitbucket-cloud','change');
  check(!by('connection-workspace-field').hidden && by('connection-token').value === '','provider form switch');
  set('connection-provider','bitbucket-server','change');
  check(by('connection-workspace-field').hidden && !by('connection-installation-field').hidden,'server form');
  set('connection-provider','github','change'); set('connection-token','fixture-token'); click('connection-submit');
  await until(()=>!by('connection-dialog').open && connections.length===1,'save connection');
  click('dismiss-connection');
  check(!by('connection-result').checkVisibility() && by('connection-rows').children.length===1,'dismiss connection notification and retain saved connection');
  [...by('connection-rows').querySelectorAll('button')].find(b=>b.textContent==='Git access').click();
  set('git-access-url',rows[0].cloneUrl); click('git-access-submit');
  await until(()=>by('git-access-list').textContent.includes(rows[0].cloneUrl),'exact Git grant');
  click('dismiss-git-access');
  check(!by('git-access-result').checkVisibility() && by('git-access-list').textContent.includes(rows[0].cloneUrl),'dismiss Git access notification and retain grant');
  click('close-git-access'); check(document.activeElement.textContent==='Git access','restore focus to updated connection');
  click('add-connection'); set('connection-name','Another account'); set('connection-token','fixture-token'); click('connection-submit');
  await until(()=>connections.length===2 && !by('connection-dialog').open,'second connection');
  check(by('dismiss-connection').checkVisibility(),'later connection save shows a fresh notification');
  click('show-repositories');
  await until(()=>!by('import-repositories').disabled,'repository library');
  click('clone-repository'); set('clone-source','https://github.com/acme/public.git');
  check(by('clone-connection').hidden && !calls.includes('clone_https_repository'),'pasting a public URL does not use an account');
  check(by('review-clone').textContent==='Clone' && by('clone-planned-destination').textContent==='D:/bare/public.git','HTTPS shows the destination and starts directly');
  click('review-clone');
  await until(()=>!by('clone-dialog').open && by('clone-feedback').textContent.includes('Cloned public'),'anonymous clone');
  check(usedCloneAccount===undefined,'public clone did not select a saved token');
  click('dismiss-clone');
  check(!by('clone-result').checkVisibility() && document.activeElement===by('clone-repository'),'dismiss completed clone and return focus');
  click('import-repositories'); check(!calls.includes('discover_repositories'),'unexpected automatic discovery');
  check(document.activeElement===by('import-connection'),'picker focus on opening import');
  click('discover-repositories');
  await until(()=>by('import-rows').children.length===3,'discovery rows');
  by('import-rows').querySelector('input[value=a]').click();
  pendingReview = true; click('review-import');
  await until(()=>typeof pendingReview==='function','review pending');
  check(by('import-query').disabled && by('import-rows').querySelector('input[value=a]').disabled,'freeze reviewed candidates');
  const previousConnection = by('import-connection').value;
  set('import-connection',previousConnection === 'auth' ? 'other' : 'auth','change');
  const lateReview = pendingReview; pendingReview = null; lateReview({token:'discarded',rows:[]});
  await until(()=>calls.includes('cancel_import_review'),'discard stale review on connection change');
  check(by('import-review').hidden && by('import-count').textContent==='0 selected','different connection resets import');
  click('discover-repositories'); await until(()=>by('import-rows').children.length===3,'second discovery');
  by('import-rows').querySelector('input[value=a]').click();
  set('import-query','/b'); click('select-import-matches');
  check(by('import-count').textContent==='2 selected','selection across searches');
  check(by('import-rows').querySelector('input[value=blocked]').disabled,'collision eligibility');
  click('review-import'); await until(()=>!by('import-review').hidden,'review');
  check(by('import-destinations').textContent.includes('D:/bare/b.git'),'absolute destination');
  const accountName = by('import-connection').selectedOptions[0].textContent;
  check(by('import-review-caption').textContent.includes('saves Git access') &&
    by('import-review-caption').textContent.includes(accountName) &&
    by('import-review-caption').textContent.includes('revoke'), 'review names the persistent Git grant and account');
  check(document.activeElement===by('back-import'),'review keyboard focus');
  click('back-import'); check(document.activeElement===by('import-query'),'restore search focus');
  check(by('import-query').value==='/b' && by('import-count').textContent==='2 selected','back retains selections');
  click('review-import'); await until(()=>!by('import-review').hidden,'second review'); click('confirm-import');
  await until(()=>typeof finishImport==='function' && by('stop-import').checkVisibility(),'active import progress');
  check(!by('dismiss-import').checkVisibility(), 'active import keeps its progress and pause controls');
  finishImport();
  await until(()=>by('import-outcomes').textContent.includes('Clone interrupted'),'per-repository outcome');
  check(by('clone-result').hidden,'single repository recovery message');
  click('dismiss-import');
  check(!by('import-outcomes').children.length && by('open-import-recovery').checkVisibility(), 'dismiss partial import results and keep recovery available');
  listFailure = true; click('open-import-recovery');
  await until(()=>by('operations-status').textContent.includes('Could not read operation records'),'recovery read failure');
  check(by('operation-list').querySelector('button').disabled,'stale operation must not resume');
  listFailure = false; click('refresh-operations'); await until(()=>by('operation-list').querySelector('button') && !by('operation-list').querySelector('button').disabled,'partial recovery');
  by('operation-list').querySelector('button').click(); await until(()=>!pendingBatch,'resume import');
  await until(()=>by('recovery-feedback').textContent.includes('2 of 2'),'successful import notification');
  click('show-repositories');
  await until(()=>!by('import-repositories').disabled,'repository library after successful resume');
  check(by('import-outcomes').children.length===2 && by('import-feedback').textContent.includes('2 of 2'),'new import results after dismissal');
  click('dismiss-import');
  check(!by('import-result').checkVisibility() && document.activeElement===by('import-repositories'),'dismiss the entire completed import notification');
  click('show-settings'); click('settings-operations');
  await until(()=>!by('refresh-operations').disabled,'operations refresh after dismissing import');
  check(!by('recovery-feedback').checkVisibility(),'dismissed import remains dismissed in recovery');
  pendingBatch = {id:'corrupt-batch',rows:[],canResume:false,detail:'The import journal contains invalid fields.'};
  await until(()=>!by('refresh-operations').disabled,'recovery reload completes');
  click('refresh-operations');
  await until(()=>by('operation-list').textContent.includes(pendingBatch.detail),'unreadable import recovery diagnosis');
  check(!by('operation-list').querySelector('button'),'corrupt import cannot resume');
  pendingBatch = null;
  click('refresh-operations');
  click('show-workspaces'); await until(()=>by('workspace-list').children.length,'workspace library');
  by('workspace-list').querySelector('[data-workspace=alpha]').click();
  await until(()=>!by('detail-view').hidden,'workspace detail');
  await until(()=>!by('add-worktree').disabled,'worktree action');
  click('add-worktree'); await until(()=>!by('review-add').disabled,'managed repository');
  const branchFields = [...by('add-inputs').querySelectorAll('select, input')].map(control => control.id);
  check(branchFields.join(',') === 'add-repository,add-branch', 'Add worktree should ask only for a repository and branch');
  set('add-branch','feature/new'); click('review-add');
  await until(()=>by('add-summary').checkVisibility(),'new branch review');
  check(/new.*local|create.*local/i.test(by('add-review-source').textContent) && by('add-review-source').textContent.includes('HEAD'),
    'review explains that the new local branch starts at local HEAD');
  check(by('add-review-commit').textContent==='a'.repeat(40),'review shows pinned starting commit');
  const priorRefreshes=calls.filter(cmd=>cmd==='workspace_status').length;
  click('confirm-add');
  await until(()=>calls.filter(cmd=>cmd==='workspace_status').length>priorRefreshes && !by('refresh').disabled,'worktree refresh after confirmation');
  click('show-settings'); click('settings-operations');
  await until(()=>by('recovery-feedback').textContent.includes('Added api'),'worktree operation in Settings');
  click('dismiss-recovery');
  check(!by('recovery-feedback').checkVisibility() && document.activeElement===by('settings-operations'),'dismiss operation from Settings');
  click('show-workspaces'); by('workspace-list').querySelector('[data-workspace=alpha]').click();
  await until(()=>!by('detail-view').hidden && !by('refresh').disabled, 'reopen added workspace');
  check(!by('add-result').checkVisibility(),'dismissed worktree notification stays closed');
  click('refresh'); click('pr-tab'); await until(()=>!by('pr-inspect').disabled,'inspection action');
  check(!calls.includes('inspect_workspace_pull_requests'),'offline local refresh');
  click('pr-inspect'); await until(()=>by('pr-rows').textContent.includes('#25'),'request results');
  check(by('pr-rows').querySelector('time')?.dateTime && by('pr-rows').textContent.includes('Checkout missing'),'per-repository observations');
  const [repo, missing, noMatch] = by('pr-rows').children;
  check(repo.querySelectorAll('h3').length === 1, 'one heading per repository');
  const records = [...repo.querySelectorAll('.pr-record')];
  check(records.length === pullRequests.length, 'each matching PR has a separate record');
  for (const [index, record] of records.entries()) {
    const [source, target] = record.querySelectorAll('code');
    const badge = record.querySelector('wa-badge');
    const open = record.querySelector('button');
    check(source?.textContent === sourceBranch && target?.textContent === pullRequests[index].targetBranch
      && target.previousElementSibling?.textContent === '→' && target.nextElementSibling === badge && badge?.textContent === 'open',
      'target, arrow and state belong to this pull request');
    const sourceBox = source.getBoundingClientRect(), headingBox = repo.querySelector('h3').getBoundingClientRect();
    check(Math.abs(sourceBox.left - headingBox.left) < 1 && sourceBox.top >= headingBox.bottom, 'branch aligns under the repository name');
    check(record.querySelectorAll('button').length === 1 && open.textContent === 'Open', 'one browser action per pull request');
    check(record.scrollWidth <= record.clientWidth + 1 && record.getBoundingClientRect().right <= window.innerWidth + 1, 'branch fits the viewport');
  }
  check(!missing.querySelector('code, button, wa-badge') && noMatch.querySelector('code')?.textContent === 'unpublished'
    && !noMatch.querySelector('button, wa-badge') && noMatch.textContent.includes('No pull requests found'), 'unmatched observations retain only the known branch');
  const open = records[1].querySelector('button');
  open.focus();
  check(document.activeElement === open && open.getAttribute('aria-label').includes('27'), 'Open is focusable and identifies its pull request');
  open.click();
  await until(()=>records[1].textContent.includes('Could not start your browser.'), 'opening failure shown beside the PR');
  open.click();
  await until(()=>browserRequests.length === 2 && !open.hasAttribute('aria-disabled'), 'retry opening a pull request');
  check(browserRequests.every(args => args.workspaceId === 'alpha' && args.repositoryId === 'a' && args.number === 27 && !('url' in args))
    && !records[1].textContent.includes('Could not start your browser.'), 'Open uses the selected observation and clears the previous error');
  pendingPR = true; click('pr-inspect');
  await until(()=>typeof pendingPR==='function','pending refresh');
  pendingStatus=true; click('refresh');
  await until(()=>typeof pendingStatus==='function','parallel local refresh');
  const localDone = pendingStatus; pendingStatus=null; localDone({rows:[],warnings:[]});
  await until(()=>!by('refresh').disabled,'independent local completion');
  check(by('pr-inspect').disabled && by('pr-rows').textContent.includes('#25'),'retain shown PR snapshot during local refresh');
  click('workspace-back'); by('workspace-list').querySelector('[data-workspace=beta]').click();
  await until(()=>by('workspace-title').textContent==='Beta','workspace switch');
  check(calls.includes('cancel_pull_request_inspection'),'workspace navigation cancels the previous provider request');
  pendingPR({workspaceId:'alpha',rows:[]});
  click('pr-tab'); await until(()=>!by('pr-inspect').disabled,'new workspace context');
  check(!by('pr-rows').textContent,'stale results');
  check(document.documentElement.scrollWidth <= window.innerWidth+1,'horizontal overflow at narrow width');
  cleanFailure = true;
  click('show-repositories');
  await until(()=>!by('import-repositories').disabled,'storage ready for private import');
  click('import-repositories'); set('import-connection','auth','change'); click('discover-repositories');
  await until(()=>by('import-rows').querySelector('input[value=b]'),'private repository');
  by('import-rows').querySelector('input[value=b]').click();
  click('review-import'); await until(()=>!by('import-review').hidden,'private repository destinations');
  click('confirm-import');
  await until(()=>!by('clone-repository').disabled && by('import-outcomes').textContent.includes('Clone interrupted'),'failed private transfer');
  click('clone-repository'); set('clone-source',rows[1].cloneUrl);
  click('review-clone');
  await until(()=>by('clone-connection').checkVisibility(),'private clone offers matching accounts');
  check(by('clone-connection').options.length===3 && !by('clone-connection').value,'several accounts require a choice');
  set('clone-connection','auth','change'); click('review-clone');
  await until(()=>!by('clone-dialog').open && usedCloneAccount==='auth','retry with selected account');
  click('clone-repository'); set('clone-source','https://enterprise.example/acme/private.git'); set('clone-id','my-private-copy');
  click('review-clone');
  await until(()=>by('clone-add-connection').checkVisibility(),'private clone offers inline setup');
  click('clone-edit-source');
  check(by('clone-source').value.includes('enterprise.example') && by('clone-id').value==='my-private-copy' && !by('clone-source').disabled,'edit a private or unavailable URL without losing the draft');
  click('review-clone'); await until(()=>by('clone-add-connection').checkVisibility(),'retry edited URL');
  click('clone-add-connection'); check(by('clone-dialog').open && by('connection-dialog').open,'setup overlays clone');
  click('cancel-connection');
  check(!by('connection-dialog').open && by('clone-source').value.includes('enterprise.example') && by('clone-id').value==='my-private-copy','cancel preserves clone details');
  click('clone-add-connection'); set('connection-name','Enterprise'); set('connection-installation','https://enterprise.example');
  set('connection-token','fixture-token'); click('connection-submit');
  await until(()=>!by('connection-dialog').open && !by('clone-dialog').open && usedCloneAccount==='enterprise','inline verify-and-save continues the original clone');
  check(by('repositories-view').checkVisibility(),'clone stayed in Repositories');
  await report('passed');
}
window.addEventListener('DOMContentLoaded',()=>run().catch(error=>report(error.stack || String(error))));
