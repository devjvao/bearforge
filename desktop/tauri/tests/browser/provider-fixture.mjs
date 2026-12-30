// Disposable renderer fixture. No provider or OS credential store is contacted.
import { checkDesktopLayout } from './layout-checks.mjs';

const connections = [];
const calls = [];
let layoutResponses;
const storageLimitation = 'Saved connections require Windows Credential Manager. This platform does not support saving connections.';
const wrongBitbucketContext = 'The Bitbucket repository API returned HTTP 404. Check the HTTPS installation URL and its context path.';
const bitbucketInstallation = 'https://bitbucket.example/bitbucket';
const bitbucketId = 'bitbucket-server';
let credentialStorageLimitation = null;
const workspaces = [{id:'alpha',name:'Alpha',folder:'D:/work/alpha',worktreeCount:1},
  {id:'beta',name:'Beta',folder:'D:/work/beta',worktreeCount:0}];
const relocatedAlpha = {...workspaces[0],folder:'D:/moved/alpha'};
const rows = [['a','team/api'],['b','other/api'],['blocked','other/blocked']].map(([id,fullName])=>({
  id,fullName,repositoryId:fullName.split('/')[1],cloneUrl:'https://github.com/' + fullName + '.git',
  disabledReason:id === 'blocked' ? 'Already managed' : null,
}));
let cleanFailure = false;
let finishImport;
let cloneReview, usedCloneAccount;
let pausedClone, abandonToken;
let archiveRecord, archiveToken, releaseFixture = false;
let orphanedConnection;
let catalogMembershipFixture = false;
let catalogStatus;
let openedCatalogWorkspace;
const catalogWorkspaces = workspaces.map((workspace,i)=>({...workspace,name:'Atlas',folder:'D:/work/'+(i+1)+'/Atlas'}));
let selected, pendingBatch, pendingPR, pendingReview, pendingStatus, listFailure = false;
let prCheckoutStatus;
let pendingAdvisory, canceledAdvisory;
let nextStorageAdvisory;
let driftRecoveryFixture;
let failAdvisoryWorkspaceStatus = false;
const bulkRepositoryIds = Array.from({length:14}, (_, index) => 'component-' + String(index + 1).padStart(2,'0'));
let bulkWorktreeAdd;
let delayedAddCatalog;
const workspaceMissing = {asset:'workspace',kind:'missing',path:'D:/work/alpha',message:'Restore the original folder if it is available.'};
const checkoutMissing = {asset:'checkout',kind:'stale_registration',path:'D:/work/beta/api',message:'The checkout is missing and its registration remains.'};
const registryMissing = {code:'registry_missing',message:'The saved registry is missing. Preserve the pending operation journals.'};
const storageMissing = {asset:'storage',kind:'missing',path:'D:/bare',message:'Restore the original bare storage folder if it is available.'};
const bareMissing = {asset:'bare',kind:'missing',path:'D:/bare/tools.git',message:'Restore the original bare repository if it is available.'};
let pendingRecovery = null;
let recoveredAlpha = false;
let successfulRelocationFixture = false;
let recreateCheckoutFixture = false;
let checkoutRecreated = false;
let recreatedCheckoutObserved = false;
let delayedRepairCatalog, delayedRepairStorage, delayedRepairStatus;
let nextRepositoryHealthRead, nextCatalogRows;
const nextConnectionReads = [];
let workspaceRoot = {kind:'unconfigured'};
let workspaceRootReview;
let workspaceRootPick, workspaceRootSaveError, namedWorkspaceResponse, backupPick;
let bareStorageReadError;
let existingFolderChoice;
let existingSelection;
const addedWorkspaces = [];
const rootFolder = 'D:/workspace roots/Team projects';
const rootBinding = 'team-projects-binding';
const existingWorkspace = {id:'picked',name:'Existing folder',folder:'D:/elsewhere/Existing folder'};
function observedWorkspaces() {
  const [alpha,beta] = workspaces;
  let first = alpha;
  if (recoveredAlpha) first = relocatedAlpha;
  else if (driftRecoveryFixture === 'paths') first = {...alpha,issue:workspaceMissing};
  return [first,beta,...addedWorkspaces.map(workspace=>({...workspace,worktreeCount:0}))];
}

function repositoryCatalog() {
  if (driftRecoveryFixture === 'registry') throw registryMissing;
  if (driftRecoveryFixture === 'empty-storage') return [];
  if (driftRecoveryFixture === 'catalog-ready') return [
    {id:'api',workspaceCount:2,workspaces:observedWorkspaces(),connectionId:'removed'},
    {id:'tools',workspaceCount:0},
  ];
  if (catalogMembershipFixture) return [
    {id:'api',workspaceCount:2,workspaces:catalogWorkspaces},
    {id:'tools',workspaceCount:1,workspaces:[catalogWorkspaces[0]]},
    {id:'unused',workspaceCount:0,workspaces:[]},
  ];
  if (bulkWorktreeAdd) return bulkRepositoryIds.map(id=>({id,
    workspaceCount:bulkWorktreeAdd.completed.some(entry=>entry.repositoryId === id) ? 1 : 0}));
  return [{id:'api', workspaceCount:0, connectionId:orphanedConnection}];
}

function repositoryHealth() {
  const entries = repositoryCatalog();
  return driftRecoveryFixture === 'catalog-ready'
    ? entries.map(entry=>entry.id === 'tools' ? {...entry,issue:bareMissing} : entry)
    : entries;
}

function checkoutStatus(branch, checkoutObservationStarted) {
  return {rows:[{id:'a',folder:'D:/work/alpha/a',branch,head:'abcdef',status:'clean',checkoutObservationStarted}],warnings:[]};
}
const sourceBranch = 'codex/2-5-add-courts-to-a-venue-with-pricing';
const pullRequests = [
  {number:25,title:'Fix workspace import',targetBranch:'main',state:'open',url:'https://github.com/acme/a/pull/25'},
  {number:27,title:'Backport import',targetBranch:'release/maintenance-for-existing-workspace-imports',state:'open',url:'https://github.com/acme/a/pull/27'},
];
const browserRequests = [];
window.__TAURI__ = {core:{Channel: class { constructor(onmessage) { this.onmessage = onmessage; } }, invoke:async (command,args={}) => {
  if (layoutResponses && Object.hasOwn(layoutResponses, command)) {
    const response = layoutResponses[command];
    return typeof response === 'function' ? response(args) : response;
  }
  calls.push(command);
  switch (command) {
    case 'list_workspaces':
      if (driftRecoveryFixture === 'registry') throw registryMissing;
      return observedWorkspaces().map(workspace=>({...workspace,workspaceObservation:calls.length}));
    case 'choose_workspace_relocation':
      if (args.workspaceId !== 'alpha') throw Error('Expected to locate Alpha');
      return {workspaceId:'alpha',savedPath:workspaces[0].folder,observedPath:relocatedAlpha.folder,savedIdentity:'vol/45',
        observedIdentity:'vol/45',identityMatch:true,blockers:[],canConfirm:true,token:'location-token',
        members:Array.from({length:12}, (_, index) => ({ repositoryId:'member-' + index,
          savedPath:workspaces[0].folder + '/member-' + index, observedPath:relocatedAlpha.folder + '/member-' + index,
          expectedBranch:'main',observedBranch:'main',expectedHead:'abc123',observedHead:'abc123',blockers:[] })),
        preserves:['Files in the original workspace.'],cannotRecover:[]};
    case 'review_missing_checkout':
      if (args.workspaceId !== 'beta' || args.repositoryId !== 'api') throw Error('Expected to review Beta/api');
      if (releaseFixture) return {workspaceId:'beta',repositoryId:'api',savedPath:checkoutMissing.path,
        barePath:'D:/bare/api.git',expectedBranch:'main',expectedHead:'abcdef',canReviewRelease:true,
        canConfirm:false,blockers:['Git still registers the missing checkout.']};
      if (recreateCheckoutFixture) return {workspaceId:'beta',repositoryId:'api',savedPath:checkoutMissing.path,
        barePath:'D:/bare/api.git',workspaceIdentityVerified:true,bareIdentityVerified:true,expectedBranch:'main',
        expectedHead:'abcdef',registrations:[],blockers:[],canConfirm:true,token:'checkout-token'};
      return {workspaceId:'beta',repositoryId:'api',savedPath:'D:/work/beta/api',barePath:'D:/bare/api.git',
        workspaceIdentityVerified:true,bareIdentityVerified:true,expectedBranch:'main',expectedHead:'abcdef',
        registrations:[{path:'D:/work/beta/api',branch:'main',head:'abcdef',locked:true,stale:true,atSavedPath:true}],
        blockers:['Resolve the locked Git registration.'],preserves:['The bare repository and its local refs.'],
        cannotRecover:['Uncommitted files from the missing checkout.']};
    case 'review_checkout_release':
      if (!releaseFixture || args.workspaceId !== 'beta' || args.repositoryId !== 'api') throw Error('Unexpected release review');
      return {workspaceId:'beta',repositoryId:'api',savedPath:checkoutMissing.path,
        barePath:'D:/bare/api.git',expectedBranch:'main',expectedHead:'abcdef',canConfirm:true,
        token:'release-token',retainedPath:'D:/bare/api.git/.bearforge-released/fixture',residualFiles:true};
    case 'begin_recovery_review': return String(calls.length);
    case 'cancel_recovery_review':
    case 'cancel_recovery_review_request': return;
    case 'list_recovery_operations': return pendingRecovery ? [pendingRecovery] : [];
    case 'confirm_recovery_repair':
      if (recreateCheckoutFixture && args.token === 'checkout-token' && args.requestId) {
        checkoutRecreated = true;
        return null;
      }
      if (args.token !== 'location-token' || !args.requestId) throw Error('Expected the reviewed recovery token');
      if (successfulRelocationFixture) {
        recoveredAlpha = true;
        return null;
      }
      pendingRecovery = {id:'reviewed-relocation',kind:'relocate',workspaceId:'alpha',
        destination:relocatedAlpha.folder,canResume:true,detail:'Ready to continue the recorded repair.'};
      throw Error('The repair was interrupted.');
    case 'resume_recovery_repair':
      if (args.id !== pendingRecovery?.id || args.kind !== 'relocate' || !args.requestId) throw Error('Expected the recorded repair');
      pendingRecovery = null;
      recoveredAlpha = true;
      return null;
    case 'begin_recovery_backup_review': return 'registry-backup-review';
    case 'cancel_recovery_backup_review': return;
    case 'choose_recovery_backup':
      if (args.scope !== 'registry' || args.requestId !== 'registry-backup-review') throw Error('Expected the registry backup review');
      if (backupPick) return backupPick.promise;
      return {scope:'registry',savedPath:'D:/data/state.json',observedPath:'D:/backup/state.json',
        members:[],blockers:['Review the operation journal before restoring this backup.']};
    case 'choose_workspace_folder':
      if (existingFolderChoice === 'cancelled') return {kind:'cancelled'};
      if (existingFolderChoice === 'unmanagedNonempty') return {kind:'unmanagedNonempty'};
      if (existingFolderChoice === 'managed') {
        return {kind:'managed',workspace:{...existingWorkspace,workspaceObservation:calls.length}};
      }
      if (existingFolderChoice === 'empty') {
        existingSelection = String(calls.length);
        return {kind:'empty',selectionId:existingSelection,folder:existingWorkspace.folder};
      }
      throw Error('Could not inspect the folder (O sistema não pode encontrar o arquivo especificado. (os error 2)).');
    case 'confirm_workspace_creation':
    case 'cancel_workspace_creation':
      if (!existingSelection || args.selectionId !== existingSelection) throw Error('Expected the active existing-folder selection');
      existingSelection = undefined;
      if (command === 'cancel_workspace_creation') return;
      addedWorkspaces.push(existingWorkspace);
      return existingWorkspace;
    case 'open_workspace': {
      const scope = catalogMembershipFixture ? catalogWorkspaces : observedWorkspaces();
      if (catalogMembershipFixture) {
        openedCatalogWorkspace = args.workspaceId;
      }
      return {...scope.find(row=>row.id===args.workspaceId),workspaceObservation:calls.length};
    }
    case 'begin_workspace_status': return String(calls.length);
    case 'cancel_workspace_status': return;
    case 'workspace_status': {
      if (failAdvisoryWorkspaceStatus) throw registryMissing;
      const scope = catalogMembershipFixture ? catalogWorkspaces : observedWorkspaces();
      const workspace = scope.find(row=>row.id===args.workspaceId);
      const workspaceObservation = calls.length;
      const observed = snapshot => ({...snapshot,workspace,workspaceObservation});
      args.onRow.onmessage({kind:'workspace',workspace,workspaceObservation});
      const emit = row => args.onRow.onmessage({kind:'row',row});
      if (driftRecoveryFixture === 'paths' && args.workspaceId === 'beta') {
        if (checkoutRecreated) {
          recreatedCheckoutObserved = true;
          const rows = [
            {id:'other',folder:'D:/work/beta/other',branch:'main',status:'dirty'},
            {id:'api',folder:checkoutMissing.path,branch:'main',expectedBranch:'main',status:'clean'},
          ];
          for (const row of rows) emit(row);
          if (delayedRepairStatus) await delayedRepairStatus.promise;
          return observed({rows,warnings:[]});
        }
        return observed({rows:[{id:'api',folder:checkoutMissing.path,expectedBranch:'main',status:'missing',issue:checkoutMissing}],warnings:[]});
      }
      if (catalogMembershipFixture) {
        const rows = ['aaa','api'].map(id=>({id,branch:'main',folder:'D:/work/Atlas/'+id,head:'abcdef',status:'clean'}));
        emit(rows[0]);
        return new Promise(resolve => {
          catalogStatus = { emitPreferred: () => emit(rows[1]),
            finish: () => resolve(observed({rows:rows.map(row=>({...row})),warnings:[]})) };
        });
      }
      if (pendingStatus) return new Promise(resolve=>{pendingStatus=snapshot=>resolve(observed(snapshot));});
      if (args.workspaceId === 'alpha' && bulkWorktreeAdd) {
        const rows = bulkWorktreeAdd.completed.map(entry=>({id:entry.repositoryId, folder:entry.destination,
          branch:entry.branch, head:entry.commit, status:'clean'}));
        for (const row of rows) emit(row);
        return observed({rows,warnings:[]});
      }
      if (args.workspaceId === 'alpha' && prCheckoutStatus) return observed(prCheckoutStatus);
      return observed({rows:[],warnings:[]});
    }
    case 'get_bare_storage':
      if (delayedRepairStorage) return delayedRepairStorage.promise;
      if (bareStorageReadError) throw bareStorageReadError;
      if (driftRecoveryFixture === 'registry') throw registryMissing;
      if (driftRecoveryFixture === 'empty-storage') {
        return {kind:'unavailable',folder:storageMissing.path,detail:storageMissing.message,issue:storageMissing};
      }
      return {kind:'verified',folder:'D:/bare'};
    case 'get_workspace_root':
      if (driftRecoveryFixture === 'registry') throw registryMissing;
      return workspaceRoot;
    case 'choose_workspace_root':
      if (workspaceRootPick) return workspaceRootPick.promise;
      workspaceRootReview = {token:String(calls.length),folder:rootFolder};
      return workspaceRootReview;
    case 'confirm_workspace_root':
    case 'cancel_workspace_root':
      if (!workspaceRootReview || args.token !== workspaceRootReview.token) throw Error('Expected the active Workspace Root review');
      workspaceRootReview = undefined;
      if (command === 'cancel_workspace_root') return;
      if (workspaceRootSaveError) throw workspaceRootSaveError;
      workspaceRoot = {kind:'verified',folder:rootFolder,binding:rootBinding};
      return workspaceRoot;
    case 'create_named_workspace': {
      if (workspaceRoot.kind !== 'verified' || args.expectedBinding !== rootBinding) throw Error('Expected the displayed Workspace Root binding');
      if (namedWorkspaceResponse) return namedWorkspaceResponse.promise;
      if (args.name === '../Outside') throw {code:'invalid_workspace_name',message:'Enter one folder name without path separators.'};
      if (args.name !== 'Release Notes') throw Error('Unexpected name submitted to named creation');
      const folder = rootFolder + '/' + args.name;
      if (addedWorkspaces.some(workspace=>workspace.folder === folder)) {
        throw {code:'workspace_destination_exists',message:'A folder with this name already exists.',path:folder};
      }
      const workspace = {id:'named',name:args.name,folder};
      addedWorkspaces.push(workspace);
      return workspace;
    }
    case 'begin_advisory_scan': return String(calls.length);
    case 'cancel_advisory_scan': canceledAdvisory = args.requestId; return;
    case 'scan_path_advisories': {
      const expected = args.scope === 'storage' ? 'D:/bare' : observedWorkspaces().find(row=>row.id===args.workspaceId)?.folder;
      if (args.expectedFolder !== expected) throw Error('Expected advisory folder binding');
      if (args.scope === 'storage' && nextStorageAdvisory) {
        nextStorageAdvisory.id = args.requestId;
        return nextStorageAdvisory.promise;
      }
      if (args.scope === 'storage') return {advisories:[
        {kind:'unregistered_bare',path:'D:/bare/manual.git'},
        {kind:'origin_changed',path:'D:/bare/api.git',repositoryId:'api'},
      ],capped:false,inaccessible:false};
      if (args.workspaceId === 'alpha') {
        if (recoveredAlpha) return {advisories:[],capped:false,inaccessible:false};
        return new Promise(resolve => {pendingAdvisory = {id:args.requestId,resolve};});
      }
      return {advisories:[
        {kind:'unmanaged_clone',path:'D:/work/beta/own'},
        {kind:'unmanaged_linked_worktree',path:'D:/work/beta/other',branch:'review',repositoryId:'api'},
      ],capped:true,inaccessible:true};
    }
    case 'list_clone_operations': if (listFailure) throw Error('Could not read operation records'); return pausedClone ? [pausedClone] : [];
    case 'review_clone_abandon':
      if (args.id !== pausedClone.id) throw Error('Wrong clone');
      abandonToken = 'abandon-' + calls.length;
      return { token: abandonToken, ...pausedClone, staging: 'D:/bare/.bearforge-clone-stage', stagingPresent: true, destinationPresent: false, registered: false };
    case 'cancel_clone_abandon':
      if (args.token !== abandonToken) throw Error('Wrong confirmation');
      abandonToken = null;
      return;
    case 'confirm_clone_abandon':
      if (args.token !== abandonToken || !abandonToken) throw Error('Missing reviewed clone');
      pausedClone = null;
      return ['D:/bare/.bearforge-clone-stage'];
    case 'list_repository_catalog':
      if (delayedAddCatalog) return delayedAddCatalog.promise;
      if (delayedRepairCatalog) return delayedRepairCatalog.promise;
      if (nextCatalogRows) {
        const entries = nextCatalogRows;
        nextCatalogRows = null;
        return entries;
      }
      return repositoryCatalog();
    case 'list_repositories': {
      if (nextRepositoryHealthRead) {
        const pending = nextRepositoryHealthRead;
        nextRepositoryHealthRead = null;
        return pending.promise;
      }
      return repositoryHealth();
    }
    case 'list_worktree_add_candidates': {
      check(args.workspaceId === 'alpha','the picker asks for candidates for the open workspace');
      const entries = repositoryCatalog();
      const members = new Set(bulkWorktreeAdd?.completed.map(entry=>entry.repositoryId));
      return {repositoryIds:entries.map(entry=>entry.id).filter(id=>!members.has(id)),catalogEmpty:entries.length === 0};
    }
    case 'repository_reassignment_options': return {origin:rows[0].cloneUrl, previousConnectionId:'removed', accounts:[
      {id:'other',name:'Replacement',authorized:connections[1].gitRepositories.includes(rows[0].cloneUrl)}]};
    case 'authorize_reassignment':
      if (args.connectionId !== 'other' || args.repositoryId !== 'api' || args.origin !== rows[0].cloneUrl) throw Error('Wrong grant');
      connections[1].gitRepositories.push(rows[0].cloneUrl);
      return;
    case 'reassign_repository':
      if (args.connectionId !== 'other' || args.repositoryId !== 'api' || args.previousConnectionId !== 'removed' || !connections[1].gitRepositories.includes(rows[0].cloneUrl)) throw Error('Wrong reassignment');
      orphanedConnection = 'other';
      return;
    case 'list_worktree_add_operations':
      if (archiveRecord?.kind === 'add') return [archiveRecord];
      if (bulkWorktreeAdd?.listError) throw bulkWorktreeAdd.listError;
      return bulkWorktreeAdd?.pending ? [bulkWorktreeAdd.pending] : [];
    case 'review_worktree_add':
      if (args.offline) return {token:'offline-token', workspaceId:args.workspaceId, workspaceFolder:'D:/work/alpha', repositoryId:args.repositoryId,
        branch:args.branch, offline:true, branchSource:'local', commit:'f'.repeat(40), destination:'D:/work/alpha/api'};
      if (args.branch === 'fast-forward') return {token:'advance-token', workspaceId:args.workspaceId, workspaceFolder:'D:/work/alpha',
        repositoryId:args.repositoryId, branch:args.branch, branchSource:'origin', previousCommit:'b'.repeat(40),
        commit:'c'.repeat(40), destination:'D:/work/alpha/api'};
      return {token:'add-token', workspaceId:args.workspaceId, workspaceFolder:'D:/work/alpha', repositoryId:args.repositoryId,
        branch:args.branch, branchSource:'newLocal', commit:'a'.repeat(40), destination:'D:/work/alpha/api'};
    case 'cancel_worktree_add_review': return;
    case 'confirm_worktree_add':
      if (args.token !== 'add-token' || !args.requestId) throw Error('Missing reviewed worktree');
      return {status:'completed'};
    case 'begin_worktree_add_batch_review':
      return bulkWorktreeAdd.reviewRequestId = 'batch-request-' + calls.length;
    case 'cancel_worktree_add_batch_request':
      if (args.requestId === bulkWorktreeAdd?.reviewRequestId) bulkWorktreeAdd.reviewRequestId = null;
      return;
    case 'review_worktree_add_batch': {
      const expected = bulkWorktreeAdd?.expected;
      check(args.requestId === bulkWorktreeAdd?.reviewRequestId && args.workspaceId === 'alpha' &&
        args.entries.length === expected?.length && expected.every(([id,branch], index) =>
        args.entries[index].repositoryId === id && args.entries[index].branch === branch),
      'one native review receives the selected repositories and their own branches');
      bulkWorktreeAdd.reviewRequestId = null;
      const entries = args.entries.map(({repositoryId,branch}, index) => ({repositoryId,branch,workspaceId:'alpha',
        workspaceFolder:workspaces[0].folder,destination:workspaces[0].folder + '/' + repositoryId,
        branchSource:index === 0 ? 'local' : 'newLocal',commit:String(index + 1).repeat(40),pointerCheckout:{kind:'none'}}));
      if (bulkWorktreeAdd.longWarning) {
        entries.at(-1).pointerCheckout = {kind:'pointers', count:40,
          paths:Array.from({length:32}, (_, index) => 'media/prototypes/viewport-assets/large-scene-texture-' + index + '.bin')};
      }
      return bulkWorktreeAdd.review = {token:'worktree-batch-' + calls.length,entries};
    }
    case 'cancel_worktree_add_batch_review':
      if (args.token === bulkWorktreeAdd?.review?.token) {
        bulkWorktreeAdd.cancelledReview = args.token;
        bulkWorktreeAdd.review = null;
      }
      return;
    case 'confirm_worktree_add_batch': {
      const fixture = bulkWorktreeAdd;
      check(args.token === fixture?.review?.token && args.requestId && args.acceptPointers === fixture.longWarning,
        'one native confirmation uses the displayed batch review token');
      const {entries} = fixture.review;
      fixture.review = null;
      if (!fixture.pause) {
        fixture.completed.push(...entries);
        return {status:'completed',entries:entries.map(entry=>({...entry,status:'completed'}))};
      }
      return new Promise(resolve=>{
        fixture.requestId = args.requestId;
        fixture.finishPause = () => {
          const [added,pending,waiting] = entries;
          fixture.completed.push(added);
          const id = 'paused-worktree-add';
          const detail = 'The checkout can continue from its journal.';
          fixture.pending = {id,workspaceId:pending.workspaceId,repositoryId:pending.repositoryId,
            destination:pending.destination,branch:pending.branch,detail,canResume:true};
          const error = {code:'worktree_add_cancelled',message:'Add worktree was paused. Check Operations and recovery for pending work.'};
          resolve({status:'stopped',entries:[{...added,status:'completed'},
            {...pending,id,status:'pending',registered:false,error},{...waiting,status:'notStarted'}]});
        };
      });
    }
    case 'pause_operation':
      if (!bulkWorktreeAdd?.finishPause) return false;
      check(args.requestId === bulkWorktreeAdd.requestId,'pause targets the active native batch');
      bulkWorktreeAdd.finishPause();
      bulkWorktreeAdd.finishPause = null;
      return true;
    case 'resume_worktree_add': {
      const pending = bulkWorktreeAdd?.pending;
      check(args.id === pending?.id && args.requestId,'resume targets the displayed per-worktree journal');
      bulkWorktreeAdd.completed.push({...pending,commit:'2'.repeat(40)});
      bulkWorktreeAdd.pending = null;
      return {status:'completed'};
    }
    case 'list_import_operations': return archiveRecord?.kind === 'import' ? [archiveRecord] : pendingBatch ? [pendingBatch] : [];
    case 'review_operation_archive':
      if (!archiveRecord || args.id !== archiveRecord.id || args.kind !== archiveRecord.kind) throw Error('Unexpected archive');
      archiveToken = 'archive-' + calls.length;
      return {token:archiveToken, id:args.id, kind:args.kind, archive:'D:/data/operations/archived/' + args.id + '.json',
        entries:Array.from({length:args.kind === 'add' ? 1 : 32}, (_,i) => ({
          repositoryId:'repo-' + i, branch:args.kind === 'add' ? 'topic' : null, destination:'D:/before/repo-' + i,
          registered:i===0, present:i!==0, staging:null, stagingPresent:false}))};
    case 'cancel_operation_archive':
      if (!archiveToken || args.token !== archiveToken) throw Error('Unreviewed cancellation');
      archiveToken = null;
      return;
    case 'confirm_operation_archive': {
      if (!archiveToken || args.token !== archiveToken) throw Error('Unreviewed archive');
      const path = 'D:/data/operations/archived/' + archiveRecord.id + '.json';
      archiveRecord = archiveToken = null;
      return path;
    }
    case 'list_connections': return nextConnectionReads.shift()?.promise ?? connections.slice();
    case 'credential_storage_limitation': return credentialStorageLimitation;
    case 'review_repository_clone':
      cloneReview={token:'clone-token',source:args.source,sourceKind:'remote',repositoryId:args.repositoryId,
        destination:'D:/bare/' + args.repositoryId + '.git'};
      return cloneReview;
    case 'review_repository_rebuild':
      if (args.repositoryId !== 'tools') throw Error('Rebuild must use the selected missing repository');
      return {token:'rebuild-token',rebuild:true,source:'https://example.test/team/tools.git',sourceKind:'remote',
        repositoryId:'tools',destination:'D:/bare/tools.git'};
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
      check(by('connection-token').value === '', 'The form clears the submitted token');
      if (record.provider === 'bitbucket-server') {
        check(record.name === 'Team' && record.username === 'fixture' && record.workspace === '', 'Server sends the connection name and username');
        if (record.installation === 'https://bitbucket.example/wrong' && token === 'fixture-token') throw wrongBitbucketContext;
        check(record.installation === bitbucketInstallation && token === 'bitbucket-retry-token', 'Server receives the corrected URL and re-entered token');
        const item = {...record,id:bitbucketId,account:'fixture',gitRepositories:[]};
        connections.push(item); return item;
      }
      check(token === 'fixture-token', 'The submitted token reached the expected provider');
      const item={...record,id:['auth','other','enterprise'][connections.length],account:'fixture',gitRepositories:[]};
      connections.push(item); return item;
    }
    case 'remove_connection': {
      check(args.connectionId === bitbucketId && connections.length === 1 && connections[0].id === bitbucketId, 'Cleanup removes the disposable Bitbucket connection');
      connections.pop(); return;
    }
    case 'replace_connection_token': {
      if (args.connectionId !== connections[0].id || args.token !== 'replacement-token' || by('replace-token-value').value !== '') {
        throw Error('Replacement token was retained or sent to the wrong account.');
      }
      return connections[0];
    }
    case 'authorize_repository_git': connections[0] = {...connections[0],gitRepositories:[args.repositoryUrl]}; return connections[0];
    case 'begin_repository_discovery': return String(calls.length);
    case 'cancel_repository_discovery': return;
    case 'discover_repositories': return {token:'catalog',rows};
    case 'review_repository_import': {
      if (args.discoveryToken !== 'catalog') throw Error('Wrong reviewed discovery');
      if (pendingReview) return new Promise(resolve=>{pendingReview=resolve;});
      const ids = new Set();
      selected = args.selections.map(({id,repositoryId}) => {
        const candidate = rows.find(row=>row.id===id && !row.disabledReason);
        if (!candidate) throw Error('Invalid provider repository ID');
        if (ids.has(repositoryId)) throw Error('Choose distinct local IDs.');
        ids.add(repositoryId);
        return {...candidate,repositoryId,destination:'D:/bare/' + repositoryId + '.git'};
      });
      return {token:'review',rows:selected};
    }
    case 'cancel_import_review': case 'get_operation_progress': return null;
    case 'confirm_repository_import': {
      if (args.token !== 'review' || !args.requestId) throw Error('Missing reviewed import');
      const results = selected.map(row => row.id === 'b'
        ? {repositoryId:row.repositoryId,status:'failed',error:'Clone interrupted'}
        : {repositoryId:row.repositoryId,status:'completed'});
      if (cleanFailure) {
        connections[0] = {...connections[0],gitRepositories:[...connections[0].gitRepositories,rows[1].cloneUrl]};
        return {id:'finished',rows:results,canResume:false};
      }
      return new Promise(resolve=>{
        finishImport = () => resolve(pendingBatch = {id:'batch',rows:results});
      });
    }
    case 'resume_repository_import': {
      if (args.id !== pendingBatch.id) throw Error('Wrong batch');
      const resumed = pendingBatch.rows.map(row=>({...row,status:'completed',error:null}));
      pendingBatch = null; return {id:'batch',rows:resumed};
    }
    case 'begin_pull_request_inspection': return String(calls.length);
    case 'cancel_pull_request_inspection': return;
    case 'inspect_workspace_pull_requests':
      if (args.workspaceId !== 'alpha') throw Error('Wrong workspace');
      if (pendingPR) return new Promise(resolve=>{pendingPR = resolve;});
      return {workspaceId:'alpha',rows:[{repositoryId:'a',branch:sourceBranch,observedAt:1800000000,checkoutObservation:20,pullRequests,error:null},
        {repositoryId:'b',branch:null,observedAt:1800000000,pullRequests:[],error:'Checkout missing'},
        {repositoryId:'c',branch:'unpublished',observedAt:0,pullRequests:[],error:null}]};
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
async function pressKey(key) {
  const response = await fetch('/fixture-key',{method:'POST',body:key});
  check(response.ok,'fixture keyboard input ' + key + ' failed ' + await response.text());
}
let reported = false;
async function report(message) {
  if (reported) return; reported=true; await fetch('/report',{method:'POST',body:message});
}
window.addEventListener('error',event=>{if(event.message) void report(event.message);});
window.addEventListener('unhandledrejection',event=>void report(String(event.reason)));

async function checkBulkWorktreeAdds() {
  const count = command => calls.filter(call=>call === command).length;
  const picker = by('add-repository-list');
  const branches = by('add-branches');
  const body = by('add-body');
  const review = by('add-review-rows');
  const results = by('add-result-rows');
  const rowFor = (parent, id) => parent.querySelector('[data-repository-id="' + id + '"]');
  function reachable(element, description) {
    element.scrollIntoView({block:'nearest'});
    const bounds = element.getBoundingClientRect();
    const hit = document.elementFromPoint(bounds.left + bounds.width / 2, bounds.top + bounds.height / 2);
    check(bounds.width > 0 && bounds.height > 0 && element.contains(hit),
      description + ' is reachable at ' + innerWidth + '×' + innerHeight);
  }
  async function reviewAndConfirm(expected, pause = false) {
    bulkWorktreeAdd.expected = expected;
    bulkWorktreeAdd.pause = pause;
    bulkWorktreeAdd.longWarning = !pause;
    const reviewsBefore = count('review_worktree_add_batch');
    const confirmsBefore = count('confirm_worktree_add_batch');
    const readsBefore = count('list_worktree_add_candidates');
    const healthChecksBefore = count('list_repositories');
    const savedReadsBefore = count('list_repository_catalog');
    reachable(by('add-worktree'),'workspace Add Worktree action');
    click('add-worktree');
    await until(()=>rowFor(picker,expected[0][0]),'managed repositories in the picker');
    check(count('list_worktree_add_candidates') === readsBefore + 1 && count('list_repositories') === healthChecksBefore,
      'the picker uses the workspace candidate list without a repository health scan');
    check(bulkWorktreeAdd.completed.every(entry=>!rowFor(picker,entry.repositoryId)),
      'already added repositories are absent from the candidate list');
    check(by('review-add').disabled,'a batch review needs a selection');
    let firstBranch;
    for (const [id, branch] of expected) {
      const checkbox = rowFor(picker,id);
      reachable(checkbox,'repository ' + id);
      checkbox.focus();
      check(document.activeElement === checkbox,'repository checkbox can receive keyboard focus');
      checkbox.click();
      const input = rowFor(branches,id);
      reachable(input,'branch field for ' + id);
      input.value = branch;
      input.dispatchEvent(new Event('input',{bubbles:true}));
      firstBranch ??= input;
      check(firstBranch === rowFor(branches,expected[0][0]),'selecting another repository keeps the existing branch input');
    }
    const filter = by('add-repository-filter');
    const [firstId] = expected[0];
    const [lastId,lastBranch] = expected.at(-1);
    filter.focus();
    set(filter.id,firstId);
    check(rowFor(picker,firstId).checked && !rowFor(picker,lastId) && rowFor(branches,lastId).value === lastBranch,
      'filtering preserves the hidden repository and its branch draft');
    set(filter.id,'no-match-for-fixture');
    await pressKey('Enter');
    check(count('review_worktree_add_batch') === reviewsBefore && document.activeElement === filter,
      'Enter in the live repository filter keeps focus without reviewing');
    set(filter.id,'');
    check(rowFor(picker,lastId).checked && document.activeElement === filter,
      'clearing the filter restores the selected repository and keeps search focus');
    check(by('review-add').textContent.includes(String(expected.length)),'review action shows the selected count');
    reachable(by('review-add'),'batch review action');
    firstBranch.focus();
    await pressKey('Enter');
    await until(()=>review.children.length === expected.length && by('confirm-add').checkVisibility(),'all reviewed worktrees');
    check(count('review_worktree_add_batch') === reviewsBefore + 1 && count('confirm_worktree_add_batch') === confirmsBefore,
      'one review precedes the explicit confirmation');
    for (const [id,branch] of expected) {
      const row = rowFor(review,id);
      check(row?.textContent.includes(branch) && row.textContent.includes(workspaces[0].folder + '/' + id),
        'review shows the branch and checkout path for ' + id);
    }
    check(by('add-review-status').textContent.includes(String(expected.length)),'review completion is announced');
    if (!pause) {
      const warning = rowFor(review,lastId).querySelector('pre');
      check(document.activeElement === body && body.scrollTop === 0 && warning.getBoundingClientRect().bottom > body.getBoundingClientRect().bottom,
        'the focusable review starts above the long LFS warning');
      await pressKey('End');
      await until(()=>body.scrollTop > 0 && warning.getBoundingClientRect().bottom <= body.getBoundingClientRect().bottom,
        'keyboard scroll reaches the end of the long LFS warning');
      for (const id of ['cancel-add','edit-add-review','confirm-add']) {
        await pressKey('Tab');
        check(document.activeElement === by(id),'keyboard reaches ' + id + ' after reading the review');
      }
      const oldToken = bulkWorktreeAdd.review.token;
      click('edit-add-review');
      await until(()=>bulkWorktreeAdd.cancelledReview === oldToken && by('review-add').checkVisibility(),'editing cancels the original review token');
      check(by('add-review-status').textContent === '','editing clears the finished review announcement');
      check(expected.every(([id,branch])=>rowFor(picker,id).checked && rowFor(branches,id).value === branch),
        'editing preserves selected repositories and their branch drafts');
      const updatedBranch = lastBranch + '-updated';
      expected.at(-1)[1] = updatedBranch;
      const changed = rowFor(branches,lastId);
      changed.value = updatedBranch;
      changed.focus();
      await pressKey('Enter');
      await until(()=>bulkWorktreeAdd.review?.token && bulkWorktreeAdd.review.token !== oldToken &&
        rowFor(review,lastId)?.textContent.includes(updatedBranch) && by('confirm-add').checkVisibility(),
        'updated branch has a fresh batch review');
      check(count('review_worktree_add_batch') === reviewsBefore + 2 && count('confirm_worktree_add_batch') === confirmsBefore,
        'editing obtains a fresh review before any confirmation');
    }
    reachable(rowFor(review,lastId).querySelector('h3'),'last reviewed repository heading');
    reachable(by('confirm-add'),'batch confirmation');
    click('confirm-add');
    await until(()=>count('confirm_worktree_add_batch') === confirmsBefore + 1 && !by('add-dialog').open,'one batch confirmation');
    if (!pause) {
      await until(()=>count('list_repository_catalog') > savedReadsBefore,'saved repository catalog refreshed after Add');
      check(count('list_repositories') === healthChecksBefore,'off-page Add refresh skips the repository health scan');
    }
  }

  bulkWorktreeAdd = {completed:[]};
  const successful = [[bulkRepositoryIds[0],'main'], [bulkRepositoryIds.at(-1),'feature/browser-bulk']];
  await reviewAndConfirm(successful);
  await until(()=>by('add-feedback').textContent.includes('2 of 2 worktrees added') &&
    !by('add-worktree').disabled && by('worktree-list').getAttribute('aria-busy')==='false' &&
    successful.every(([id])=>by('repository-rows').textContent.includes(id)),'bulk success and workspace refresh');
  check(successful.every(([id])=>rowFor(results,id)?.textContent.includes('Added')),'each successful addition is reported');
  bulkWorktreeAdd.listError = Error('Could not check worktree journals.');
  click('show-workspaces');
  await until(()=>by('workspace-list').querySelector('[data-workspace=alpha]'),'workspace after completed batch');
  by('workspace-list').querySelector('[data-workspace=alpha]').click();
  await until(()=>by('add-recovery-error').checkVisibility(),'recovery-list error beside the completed outcome');
  check(by('add-recovery-error').textContent.includes('Could not check worktree journals') &&
    by('add-feedback').textContent.includes('2 of 2 worktrees added') && by('add-worktree').disabled,
    'recovery-list failure explains the disabled Add action without replacing the batch outcome');
  bulkWorktreeAdd.listError = null;
  click('open-add-recovery');
  await until(()=>!by('refresh-operations').disabled,'operations list recovers');
  click('show-workspaces');
  by('workspace-list').querySelector('[data-workspace=alpha]').click();
  await until(()=>!by('add-worktree').disabled,'workspace actions return after recovery-list retry');
  click('dismiss-add');
  check(document.activeElement === by('add-worktree'),'dismiss focuses the workspace Add action');

  const interrupted = [[bulkRepositoryIds[1],'main'], [bulkRepositoryIds[2],'release/paused'], [bulkRepositoryIds.at(-2),'feature/later']];
  await reviewAndConfirm(interrupted,true);
  await until(()=>by('stop-add').checkVisibility() && !by('stop-add').disabled,'active batch can be paused');
  reachable(by('stop-add'),'active batch Pause');
  click('stop-add');
  await until(()=>by('add-feedback').textContent.includes('1 of 3 worktrees added') && by('open-add-recovery').checkVisibility(),
    'partial outcome and recovery action');
  const interruptedStatuses = ['Added','Pending recovery','Not started'];
  for (const [index,[id]] of interrupted.entries()) {
    const status = interruptedStatuses[index];
    check(rowFor(results,id)?.textContent.includes(status),'partial outcome reports ' + id + ' as ' + status);
  }
  check(rowFor(results,interrupted[1][0]).textContent.includes('Add worktree was paused'),
    'the interrupted row shows the native error alongside recovery');
  check(by('add-feedback').textContent.includes('Add worktree was paused') &&
    by('add-feedback').textContent.includes('Resume the pending worktree') &&
    rowFor(results,interrupted[2][0]).textContent.includes(interrupted[2][1]),
    'the live summary explains recovery and the unstarted result preserves its branch');
  check(by('open-add-recovery').compareDocumentPosition(results) & Node.DOCUMENT_POSITION_FOLLOWING,
    'the recovery action comes before the outcome list');
  reachable(by('open-add-recovery'),'recovery action after pause');
  click('open-add-recovery');
  const resume = () => by('operation-list').querySelector('button[data-resume-id="paused-worktree-add"]');
  await until(()=>resume() && !resume().disabled,'pending worktree can be resumed from Settings');
  check(by('operation-list').textContent.includes(interrupted[1][1]),'recovery shows the interrupted branch');
  reachable(resume(),'resume interrupted worktree');
  resume().click();
  await until(()=>!resume() && by('recovery-feedback').textContent.includes('2 of 3 worktrees added'),'resume the recorded checkout');
  check(by('recovery-add-workspace').textContent.includes(workspaces[0].name),
    'saved batch results identify the workspace in Settings');
  click('dismiss-recovery');
  click('show-workspaces');
  by('workspace-list').querySelector('[data-workspace=alpha]').click();
  await until(()=>by('repository-rows').textContent.includes(interrupted[1][0]) && by('worktree-list').getAttribute('aria-busy')==='false',
    'resumed checkout is visible in the workspace');
  check(!by('repository-rows').textContent.includes(interrupted[2][0]),'the unstarted checkout still needs its own review');
  bulkWorktreeAdd = null;
}

async function checkWorkspaceRootFlows() {
  function reachable(id) {
    const element = by(id);
    element.scrollIntoView({block:'nearest'});
    const bounds = element.getBoundingClientRect();
    const hit = document.elementFromPoint(bounds.left + bounds.width / 2, bounds.top + bounds.height / 2);
    check(bounds.width > 0 && bounds.height > 0 && element.contains(hit),
      id + ' is reachable at ' + innerWidth + '×' + innerHeight);
  }

  function count(command) {
    return calls.filter(call=>call === command).length;
  }

  driftRecoveryFixture = undefined;
  click('show-workspaces');
  await until(()=>by('workspace-list').checkVisibility(), 'workspace library for Add Workspace checks');
  for (const [id,label] of [['add-workspace','Add Workspace'],['choose-folder','Add Existing Workspace']]) {
    check(by(id).textContent.trim() === label, 'Workspaces presents ' + label);
    reachable(id);
  }

  const namedDialog = by('named-workspace-dialog');
  const existingDialog = by('workspace-confirmation');
  const rootDialog = by('workspace-root-confirmation');
  const firstNamedCount = count('create_named_workspace');
  let pickerCount = count('choose_workspace_folder');
  click('add-workspace');
  await until(()=>namedDialog.open && by('open-workspace-root-settings').checkVisibility(),
    'unset Workspace Root links to Settings');
  check(by('create-named-workspace').disabled && count('choose_workspace_folder') === pickerCount,
    'unset Workspace Root blocks named creation without opening the folder picker');
  reachable('cancel-named-workspace');
  Object.defineProperty(by('add-workspace'), 'checkVisibility', { configurable: true, value: undefined });
  click('cancel-named-workspace');
  await until(()=>!namedDialog.open && document.activeElement === by('add-workspace'), 'cancel focuses Add Workspace');
  delete by('add-workspace').checkVisibility;

  existingFolderChoice = 'cancelled';
  click('choose-folder');
  await until(()=>!by('choose-folder').disabled && count('choose_workspace_folder') === pickerCount + 1,
    'cancelled existing folder picker');
  check(!existingDialog.open, 'cancelled picker leaves the existing-folder dialog closed');
  existingFolderChoice = 'empty';
  click('choose-folder');
  await until(()=>existingDialog.open, 'existing empty folder confirmation with Workspace Root unset');
  check(by('create-path').textContent === existingWorkspace.folder, 'existing-folder review shows the selected path');
  reachable('cancel-create');
  click('cancel-create');
  await until(()=>!existingDialog.open && document.activeElement === by('choose-folder'), 'cancel focuses Add Existing Workspace');
  check(!existingSelection, 'existing-folder cancellation releases the native selection');

  click('choose-folder');
  await until(()=>existingDialog.open, 'reselect the empty existing folder');
  reachable('create-workspace');
  click('create-workspace');
  await until(()=>!existingDialog.open && by('workspace-title').textContent === existingWorkspace.name &&
    document.activeElement === by('workspace-title'), 'registered existing workspace opens with focus');
  check(count('create_named_workspace') === firstNamedCount, 'Add Existing Workspace never invokes named creation');
  click('workspace-back');
  await until(()=>by('workspace-list').querySelector('[data-workspace=picked]'), 'existing registration appears in the library');

  click('add-workspace');
  await until(()=>by('open-workspace-root-settings').checkVisibility(), 'Workspace Root settings shortcut');
  reachable('open-workspace-root-settings');
  click('open-workspace-root-settings');
  await until(()=>!namedDialog.open && by('workspace-root-settings').checkVisibility() &&
    !by('choose-workspace-root').disabled, 'Workspace Root under Settings → Storage');
  check(by('storage-folder').textContent === 'D:/bare', 'bare repository location is still visible in Storage');
  reachable('choose-workspace-root');
  click('choose-workspace-root');
  await until(()=>rootDialog.open, 'Workspace Root folder review');
  check(rootDialog.textContent.includes(rootFolder), 'Workspace Root review displays the selected folder');
  reachable('cancel-workspace-root');
  click('cancel-workspace-root');
  await until(()=>!rootDialog.open && document.activeElement === by('choose-workspace-root'), 'cancel focuses Choose Workspace Root');
  check(workspaceRoot.kind === 'unconfigured', 'cancelling the root review leaves the setting unset');
  click('choose-workspace-root');
  await until(()=>rootDialog.open, 'new Workspace Root folder review');
  reachable('confirm-workspace-root');
  click('confirm-workspace-root');
  await until(()=>!rootDialog.open && by('workspace-root-folder').textContent === rootFolder, 'saved Workspace Root');
  check(by('storage-folder').textContent === 'D:/bare', 'saving Workspace Root leaves bare repository location intact');
  check(by('choose-workspace-root').textContent === 'Change Workspace Root' &&
    by('recheck-workspace-root').textContent === 'Check Workspace Root again', 'saved Workspace Root controls identify their target');

  bareStorageReadError = registryMissing;
  click('recheck-storage');
  const backupButton = by('review-storage-registry-backup');
  await until(()=>backupButton.checkVisibility() && !backupButton.disabled, 'bare storage registry warning alongside a usable Workspace Root');
  workspaceRootPick = Promise.withResolvers();
  by('choose-workspace-root').focus();
  click('choose-workspace-root');
  await until(()=>backupButton.disabled, 'Workspace Root picking disables registry backup');
  const backupCalls = count('begin_recovery_backup_review');
  backupButton.dispatchEvent(new Event('click'));
  workspaceRootPick.resolve(null);
  workspaceRootPick = null;
  await until(()=>document.activeElement === by('choose-workspace-root') && !backupButton.disabled,
    'native Workspace Root picker cancellation returns focus without a review');
  check(backupCalls === count('begin_recovery_backup_review'), 'blocked registry backup did not reserve a picker');

  backupPick = Promise.withResolvers();
  click('review-storage-registry-backup');
  await until(()=>by('choose-workspace-root').disabled && count('begin_recovery_backup_review') === backupCalls + 1,
    'registry backup picking disables Workspace Root choice');
  const rootPicks = count('choose_workspace_root');
  by('choose-workspace-root').dispatchEvent(new Event('click'));
  backupPick.resolve(null);
  backupPick = null;
  await until(()=>!by('drift-recovery-dialog').open && !by('choose-workspace-root').disabled, 'registry backup picker canceled');
  check(rootPicks === count('choose_workspace_root'), 'blocked Workspace Root choice did not open a picker');
  bareStorageReadError = undefined;

  const proposedFolder = 'E:\\Proposed Workspace Root';
  const proposedIssue = {asset:'workspace_root',kind:'missing',path:'\\\\?\\' + proposedFolder,message:'Proposed folder went missing.'};
  const proposedError = {code:'workspace_root_missing',message:proposedIssue.message,issue:proposedIssue};
  workspaceRootPick = Promise.withResolvers();
  click('choose-workspace-root');
  workspaceRootPick.reject(proposedError);
  workspaceRootPick = null;
  await until(()=>by('workspace-root-error-path').textContent === proposedFolder &&
    document.activeElement === by('choose-workspace-root'), 'rejected Workspace Root picker shows the proposed path and restores focus');
  check(by('workspace-root-folder').textContent === rootFolder, 'picker failure preserves the saved root display');

  workspaceRootReview = {token:'proposed-review',folder:proposedIssue.path};
  workspaceRootPick = {promise:Promise.resolve(workspaceRootReview)};
  click('choose-workspace-root');
  await until(()=>rootDialog.open, 'proposed Workspace Root review');
  workspaceRootPick = null;
  workspaceRootSaveError = proposedError;
  click('confirm-workspace-root');
  await until(()=>!rootDialog.open && by('workspace-root-error-path').textContent === proposedFolder &&
    by('workspace-root-folder').textContent === rootFolder, 'rejected Workspace Root save shows proposed and saved paths separately');
  workspaceRootSaveError = undefined;

  for (const retry of ['recheck-workspace-root','recheck-storage']) {
    driftRecoveryFixture = 'registry';
    click('settings-storage');
    await until(()=>by('storage-error').textContent === registryMissing.message &&
      by('workspace-root-error-message').textContent === registryMissing.message, 'both Storage reads report registry loss');
    driftRecoveryFixture = undefined;
    click(retry);
    await until(()=>by('workspace-root-error').hidden && by('storage-error').hidden &&
      !by('choose-workspace-root').disabled && !by('choose-storage').disabled && backupButton.hidden,
      retry + ' clears both panels after registry recovery');
  }

  click('show-workspaces');
  pickerCount = count('choose_workspace_folder');
  const rootReads = count('get_workspace_root');
  click('add-workspace');
  await until(()=>namedDialog.open && by('named-workspace-root').textContent === rootFolder &&
    document.activeElement === by('workspace-name'), 'named creation displays the verified root and focuses the name');
  check(count('get_workspace_root') > rootReads, 'opening Add Workspace reads the current root');
  reachable('workspace-name');
  set('workspace-name','../Outside');
  reachable('create-named-workspace');
  namedWorkspaceResponse = Promise.withResolvers();
  by('workspace-name').focus();
  by('named-workspace-form').requestSubmit(by('create-named-workspace'));
  await until(()=>by('workspace-name').disabled, 'name input is disabled during submitted creation');
  namedWorkspaceResponse.reject({code:'invalid_workspace_name',message:'Enter one folder name without path separators.'});
  namedWorkspaceResponse = null;
  await until(()=>by('named-workspace-error').textContent.includes('without path separators') &&
    document.activeElement === by('workspace-name'), 'inline delayed name refusal restores input focus');
  check(by('workspace-name').value === '../Outside' && namedDialog.open, 'invalid name remains editable');
  reachable('named-workspace-error');

  set('workspace-name','Release Notes');
  namedWorkspaceResponse = Promise.withResolvers();
  by('named-workspace-form').requestSubmit(by('create-named-workspace'));
  await until(()=>by('workspace-name').disabled, 'binding revalidation is pending');
  namedWorkspaceResponse.reject({code:'stale_workspace_root',message:'Check the current Workspace Root.'});
  namedWorkspaceResponse = null;
  await until(()=>document.activeElement === by('recheck-named-workspace-root') &&
    by('open-workspace-root-settings').checkVisibility() && by('create-named-workspace').disabled,
    'stale binding refuses creation and focuses the recheck action');
  click('recheck-named-workspace-root');
  await until(()=>!by('create-named-workspace').disabled && by('workspace-name').value === 'Release Notes',
    'checking the new binding keeps the typed workspace name');
  reachable('create-named-workspace');
  click('create-named-workspace');
  await until(()=>!namedDialog.open && by('workspace-title').textContent === 'Release Notes' &&
    document.activeElement === by('workspace-title'), 'named creation opens the empty workspace with focus');
  check(by('workspace-path').textContent === rootFolder + '/Release Notes', 'the workspace opens under the selected root');
  check(count('choose_workspace_folder') === pickerCount, 'Add Workspace never invokes the existing-folder picker');
  click('workspace-back');
  await until(()=>by('workspace-list').querySelector('[data-workspace=named]'), 'named workspace appears in the library');
  click('add-workspace');
  await until(()=>namedDialog.open && document.activeElement === by('workspace-name'), 'another named workspace form');
  set('workspace-name','Release Notes');
  click('create-named-workspace');
  await until(()=>by('named-workspace-error').textContent.includes('already exists'), 'inline destination collision');
  check(addedWorkspaces.filter(workspace=>workspace.id === 'named').length === 1, 'the collision leaves one registered workspace');
  reachable('named-workspace-error');
  reachable('cancel-named-workspace');
  click('cancel-named-workspace');
  await until(()=>!namedDialog.open && document.activeElement === by('add-workspace'), 'cancel after collision returns focus');

  click('add-workspace');
  await until(()=>namedDialog.open && !by('create-named-workspace').disabled, 'ready to check partial folder creation');
  set('workspace-name','Detached');
  namedWorkspaceResponse = Promise.withResolvers();
  click('create-named-workspace');
  const detachedPath = rootFolder + '/Detached';
  namedWorkspaceResponse.reject({code:'workspace_folder_created',message:'The folder was created. Use Add Existing Workspace.',path:detachedPath});
  namedWorkspaceResponse = null;
  await until(()=>by('register-created-workspace').checkVisibility(), 'detached folder action is available');
  existingFolderChoice = 'cancelled';
  click('register-created-workspace');
  await until(()=>!namedDialog.open && by('workspace-creation-recovery').checkVisibility() &&
    by('workspace-creation-recovery-path').textContent === detachedPath &&
    document.activeElement === by('workspace-creation-recovery-detail'), 'canceling the recovery picker preserves the detached path');
  click('dismiss-creation-recovery');

  set('workspace-search','hidden by the active search');
  click('add-workspace');
  await until(()=>namedDialog.open && !by('create-named-workspace').disabled, 'ready to check uncertain registration');
  set('workspace-name','Check status');
  namedWorkspaceResponse = Promise.withResolvers();
  click('create-named-workspace');
  const unconfirmed = {id:'unconfirmed',name:'Check status',folder:rootFolder + '/Check status'};
  addedWorkspaces.push(unconfirmed);
  namedWorkspaceResponse.reject({code:'workspace_creation_unconfirmed',message:'Refresh Workspaces before retrying.',path:unconfirmed.folder});
  namedWorkspaceResponse = null;
  await until(()=>by('refresh-workspace-library').checkVisibility(), 'uncertain registry publication offers a refresh');
  click('refresh-workspace-library');
  await until(()=>!namedDialog.open && by('workspace-search').value === '' &&
    by('workspace-list').querySelector('[data-workspace=unconfirmed]') &&
    by('workspace-creation-recovery-path').textContent === unconfirmed.folder,
    'refresh clears the active filter and keeps the uncertain path visible');
  click('dismiss-creation-recovery');

  const issue = {asset:'workspace_root',kind:'missing',path:rootFolder,message:'Choose an available Workspace Root.'};
  workspaceRoot = {kind:'unavailable',folder:rootFolder,detail:issue.message,issue};
  click('add-workspace');
  await until(()=>by('open-workspace-root-settings').checkVisibility() &&
    by('named-workspace-root').textContent === rootFolder, 'missing Workspace Root shows its saved path');
  check(by('create-named-workspace').disabled, 'missing Workspace Root blocks named creation');
  namedDialog.dispatchEvent(new Event('cancel',{cancelable:true}));
  await until(()=>!namedDialog.open && document.activeElement === by('add-workspace'), 'Escape dismissal restores the opener');

  existingFolderChoice = 'unmanagedNonempty';
  click('choose-folder');
  await until(()=>by('notice').checkVisibility() && by('notice').textContent.includes('contains files'), 'nonempty unregistered folder warning');
  check(!existingDialog.open, 'the nonempty folder does not trigger registration');
  click('dismiss-notice');
  existingFolderChoice = 'managed';
  click('choose-folder');
  await until(()=>by('workspace-title').textContent === existingWorkspace.name && by('detail-view').checkVisibility(),
    'the existing picker reopens a registered workspace while Workspace Root is missing');
  check(document.documentElement.scrollWidth <= innerWidth + 1 &&
    document.documentElement.scrollHeight <= innerHeight + 1, 'workspace actions keep scrolling inside the shell');
}

async function checkWorkspaceRemoval() {
  const keep = {id:'keep', name:'Keep', folder:'D:/work/keep', worktreeCount:18};
  const drop = {id:'drop', name:'Drop', folder:'D:/work/drop', worktreeCount:18};
  let registered = [keep, drop];
  let opened, pending, blocked = true;
  const confirmations = [];
  const dialog = by('drift-recovery-dialog');
  const facts = by('drift-recovery-facts');
  const confirm = by('drift-recovery-confirm');
  const card = id => by('workspace-list').querySelector('[data-workspace=' + id + ']');
  const visible = element => {
    const rect = element.getBoundingClientRect();
    return element.contains(document.elementFromPoint(rect.left + rect.width / 2, rect.top + rect.height / 2));
  };
  layoutResponses = {
    list_workspaces: () => registered,
    open_workspace: args => opened = registered.find(item => item.id === args.workspaceId),
    workspace_status: {rows:[], warnings:[]},
    list_recovery_operations: () => pending ? [pending] : [],
    review_workspace_removal: ({workspaceId, expectedFolder, deleteFolder, requestId}) => {
      check(workspaceId === opened.id && expectedFolder === opened.folder && requestId, 'review binds the displayed workspace');
      const refused = deleteFolder && blocked;
      return {workspaceId, folder:expectedFolder, deleteFolder, canConfirm:!refused,
        token:refused ? undefined : (deleteFolder ? 'delete-' : 'keep-') + workspaceId,
        blockers:refused ? ['File outside a checkout at \\\\?\\D:\\work\\keep\\notes.txt'] : [],
        members:Array.from({length:18}, (_,i)=>({repositoryId:'repo-' + i, branch:'main', head:deleteFolder ? 'abcdef' : null,
          path:expectedFolder + '/repo-' + i, blockers:refused && i === 17 ? ['Ignored file build.log'] : []}))};
    },
    confirm_recovery_repair: ({token, requestId}) => {
      check(requestId, 'workspace removal uses the operation request');
      confirmations.push(token);
      if (token === 'delete-drop') {
        pending = {kind:'remove', id:'interrupted', destination:drop.folder, workspaceId:drop.id,
          repositoryId:null, detail:'Folder deletion paused.', canResume:true};
        throw {code:'workspace_removal_canceled', message:'Workspace removal paused.'};
      }
      check(token === 'keep-keep', 'normal removal consumes only the unregister token');
      registered = [drop];
      return null;
    },
    resume_recovery_repair: ({kind, id, requestId}) => {
      check(kind === 'remove' && id === pending.id && requestId, 'resume names the exact deletion checkpoint');
      pending = null;
      registered = [];
      return null;
    },
  };
  async function review(id) {
    await until(()=>card(id), 'saved workspace for removal');
    card(id).click();
    const action = by('remove-workspace');
    await until(()=>action.checkVisibility() && !action.disabled, 'workspace removal action');
    action.focus();
    await pressKey('Enter');
    await until(()=>dialog.open && !confirm.hidden && !confirm.disabled, 'normal workspace removal review');
    check(confirm.textContent === 'Remove workspace' && facts.textContent.includes('registrations will stay') &&
      facts.textContent.includes(opened.folder + '/repo-17') && document.activeElement === by('drift-recovery-close'),
      'a new review always defaults to keeping files and Git registrations');
    by('change-removal-mode').focus();
    await pressKey('Enter');
    await until(()=>facts.textContent.includes('permanently deletes'), 'explicit folder deletion review');
    const end = facts.lastElementChild.lastElementChild;
    end.scrollIntoView({block:'nearest'});
    check(facts.scrollTop > 0 && visible(end) && visible(by('drift-recovery-close')) &&
      dialog.scrollWidth <= dialog.clientWidth + 1, 'last repository evidence and controls remain reachable');
  }
  click('show-workspaces');
  await review('keep');
  check(confirm.hidden && facts.textContent.includes('at D:\\work\\keep\\notes.txt') && facts.textContent.includes('Ignored file build.log')
    && !confirmations.length, 'unsafe deletion identifies both workspace and checkout blockers and cannot run');
  click('change-removal-mode');
  await until(()=>!confirm.hidden && confirm.textContent === 'Remove workspace', 'new keep-folder review');
  click('drift-recovery-confirm');
  await until(()=>!dialog.open && !card('keep') && card('drop') && by('removal-feedback').textContent.includes('kept at'),
    'unregister returns to the remaining workspace list');
  check(document.activeElement === by('workspaces-title') && by('workspace-feature').hidden &&
    !localStorage.getItem('bearforge.lastOpenedWorkspace'), 'removal restores focus and clears recent selection');
  click('dismiss-removal');
  blocked = false;
  await review('drop');
  check(visible(confirm) && confirm.textContent === 'Delete folder and contents' && confirmations.length === 1,
    'deletion requires a separate visible confirmation after inspection');
  click('drift-recovery-confirm');
  await until(()=>by('drift-recovery-resume-hint').checkVisibility() && by('drift-recovery-error').textContent.includes('paused'),
    'pending deletion and native error remain visible');
  check(by('drift-recovery-error').dataset.errorCode === 'workspace_removal_canceled' &&
    document.activeElement === by('drift-recovery-error') && visible(by('drift-recovery-close')),
    'pause preserves the native error code and moves focus to the error');
  click('drift-recovery-close');
  click('show-settings');
  click('settings-operations');
  const resume = () => by('operation-list').querySelector('[data-resume-id=interrupted]:enabled');
  await until(resume, 'recorded deletion available');
  check(resume().textContent === 'Resume folder deletion' && by('operation-list').textContent.includes(drop.folder),
    'the pending deletion names the action and path');
  resume().click();
  await until(()=>!resume() && by('recovery-feedback').textContent.includes('folder deleted'), 'resumed deletion outcome');
  click('show-workspaces');
  await until(()=>!card('drop') && by('workspace-list-state').checkVisibility(), 'deletion refreshes the workspace library');
  layoutResponses = null;
}

async function run() {
  await until(()=>by('workspace-list')?.children.length,'initial workspace cards');
  orphanedConnection = 'removed';
  click('show-repositories');
  await until(()=>by('catalog-rows').querySelector('[data-reassign]')?.checkVisibility(), 'catalog offers reassignment for a removed connection');
  orphanedConnection = null;
  click('show-workspaces');
  catalogMembershipFixture = true;
  click('show-repositories');
  const catalogLinks = () => [...by('catalog-rows').querySelectorAll('a[data-workspace-id]')];
  await until(()=>catalogLinks().length===3, 'catalog links for zero, one and two memberships');
  check(by('catalog-rows').textContent.includes('0 workspaces'),'unused repository shows zero memberships');
  set('repository-filter','nothing-matches','input');
  check(!catalogLinks().length && by('catalog-state').textContent.includes('No repositories match'),'empty repository filter');
  set('repository-filter','Atlas','input');
  check(catalogLinks().length===3 && !by('catalog-rows').textContent.includes('unused'),'filter by workspace display name');
  const target = catalogLinks().find(link=>link.dataset.workspaceId==='beta');
  target.focus();
  check(document.activeElement===target && target.tabIndex===0,'duplicate workspace link can receive keyboard focus');
  target.click();
  await until(()=>openedCatalogWorkspace==='beta' && catalogStatus && by('detail-title').textContent==='aaa','first status row in the selected workspace');
  const firstRow = by('repository-rows').querySelector('button');
  firstRow.focus();
  check(document.activeElement===firstRow && by('worktree-list').getAttribute('aria-busy')==='true','first row receives focus during the scan');
  catalogStatus.emitPreferred();
  await until(()=>by('detail-title').textContent==='api','selected repository detail as its status arrives');
  check(document.activeElement===firstRow && by('worktree-list').getAttribute('aria-busy')==='true','later status row preserves focus on the existing row');
  catalogStatus.finish();
  await until(()=>by('worktree-list').getAttribute('aria-busy')==='false','ordered status snapshot');
  check(document.activeElement===firstRow && by('detail-title').textContent==='api','final snapshot preserves focus and repository selection');
  catalogMembershipFixture = false;
  set('repository-filter','','input');
  click('show-workspaces');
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
  pausedClone = {id:'paused-id', repositoryId:'paused', source:'D:/work/seed', sourceKind:'local',
    destination:'D:/bare/paused.git', canResume:true, canAbandon:true, detail:'Interrupted during staging.'};
  await until(()=>!by('refresh-operations').disabled,'initial recovery list');
  click('refresh-operations');
  const abandonButton = () => by('operation-list').querySelector('[data-abandon-id]');
  await until(()=>abandonButton() && !abandonButton().disabled,'standalone clone abandon action');
  abandonButton().click();
  await until(()=>by('abandon-dialog')?.open && !by('confirm-abandon').disabled,'abandon confirmation');
  for (const value of ['paused-id','D:/work/seed','D:/bare/paused.git','D:/bare/.bearforge-clone-stage']) {
    check(by('abandon-dialog').textContent.includes(value), 'abandon preview shows ' + value);
  }
  click('cancel-abandon');
  await until(()=>!by('abandon-dialog').open && !abandonToken,'cancel abandon review');
  check(abandonButton()?.checkVisibility() && !calls.includes('confirm_clone_abandon'),'canceled clone remains pending');
  check(document.activeElement === abandonButton(), 'cancel returns focus to Abandon');
  abandonButton().click();
  await until(()=>by('abandon-dialog').open && !by('confirm-abandon').disabled,'new abandon confirmation');
  click('confirm-abandon');
  await until(()=>by('operations-status').textContent.includes('No unfinished') && !abandonButton(),'retired clone journal');
  check(by('recovery-feedback').textContent.includes('D:/bare/.bearforge-clone-stage'),'preserved clone staging path');
  check(document.activeElement === by('recovery-feedback'), 'abandon result receives focus');
  click('dismiss-recovery');
  for (const kind of ['import', 'add']) {
    archiveRecord = {kind,id:'paused-' + kind,repositoryId:'repo-0',workspaceId:'alpha',
      branch:'topic',destination:'D:/before/repo-0',canResume:true,canArchive:true,rows:[]};
    await until(()=>!by('refresh-operations').disabled,'recovery refresh ready');
    click('refresh-operations');
    await until(()=>abandonButton()?.dataset.workflow === kind && !abandonButton().disabled,'archive action for ' + kind);
    abandonButton().click();
    await until(()=>by('abandon-dialog').open && !by('confirm-abandon').disabled,'archive confirmation for ' + kind);
    const paths = by('abandon-paths');
    const last = paths.lastElementChild;
    last.scrollIntoView({block:'nearest'});
    const bounds = last.getBoundingClientRect();
    check(last.textContent.includes(kind === 'import' ? 'repo-31' : 'topic') && bounds.bottom <= innerHeight &&
      by('confirm-abandon').getBoundingClientRect().bottom <= innerHeight && by('abandon-dialog').scrollWidth <= by('abandon-dialog').clientWidth + 1,
      'archive details and confirmation fit for ' + kind);
    click('confirm-abandon');
    await until(()=>!archiveRecord && !by('abandon-dialog').open && by('recovery-feedback').textContent.includes('paused-' + kind + '.json'),
      'archived ' + kind + ' record and retained files');
    click('dismiss-recovery');
  }
  click('settings-storage');
  check(by('storage-panel').checkVisibility() && !by('operations-panel').checkVisibility(), 'return to Storage');
  click('show-repositories');
  await until(()=>!by('import-repositories').disabled,'verified storage');
  click('import-repositories'); click('import-open-connections');
  credentialStorageLimitation = storageLimitation;
  click('add-connection');
  check(!by('connection-dialog').open, 'Connections does not open token entry without credential storage');
  await until(()=>by('connection-result').checkVisibility() && by('connection-result').textContent === storageLimitation,'Connections explains unavailable credential storage');
  check(!calls.includes('save_connection'),'Connections did not send a token');
  click('dismiss-connection');
  credentialStorageLimitation = null;
  click('add-connection'); await until(()=>by('connection-dialog').open,'Connections token entry');
  set('connection-name','Team'); set('connection-token','cleared');
  set('connection-provider','bitbucket-cloud','change');
  check(!by('connection-workspace-field').hidden && by('connection-token').value === '','provider form switch');
  check(by('connection-installation-hint').hidden && by('connection-token-hint').hidden, 'Cloud excludes Server guidance');
  set('connection-provider','bitbucket-server','change');
  check(by('connection-workspace-field').hidden && !by('connection-installation-field').hidden,'server form');
  check(by('connection-installation-hint').checkVisibility() && by('connection-installation-hint').textContent.includes('context path') &&
    by('connection-installation').getAttribute('aria-describedby') === 'connection-installation-hint', 'Server installation guidance describes its input');
  check(by('connection-username-caption').textContent === 'Bitbucket username' && by('connection-token-hint').checkVisibility() &&
    by('connection-token-hint').textContent.includes('personal HTTP access token') &&
    by('connection-token').getAttribute('aria-describedby') === 'connection-token-hint', 'Server account and token guidance describes the expected credentials');
  for (const provider of ['bitbucket-cloud','github']) {
    set('connection-provider',provider,'change');
    check(by('connection-installation-hint').hidden && by('connection-token-hint').hidden &&
      !by('connection-installation').hasAttribute('aria-describedby') && !by('connection-token').hasAttribute('aria-describedby'),
    `${provider} clears the Server guidance and both input descriptions`);
    set('connection-provider','bitbucket-server','change');
  }
  set('connection-installation','https://bitbucket.example/wrong'); set('connection-username','fixture'); set('connection-token','fixture-token');
  const connectionDialog = by('connection-dialog');
  const connectionSubmit = by('connection-submit');
  connectionSubmit.focus();
  check(document.activeElement === connectionSubmit && connectionSubmit.getBoundingClientRect().bottom <= innerHeight, 'Server verify remains reachable');
  click('connection-submit');
  const connectionError = by('connection-error');
  await until(()=>connectionError.textContent === wrongBitbucketContext, 'Server verification diagnostic');
  check(connectionDialog.open && by('connection-token').value === '' &&
    document.activeElement === by('connection-token') && connections.length === 0, 'a stage diagnostic leaves the form ready to retry without the token');
  connectionError.scrollIntoView({block:'nearest',behavior:'instant'});
  const alertBounds = connectionError.getBoundingClientRect();
  const alertCenterX = (alertBounds.left + alertBounds.right) / 2;
  check(alertBounds.top >= 0 && alertBounds.bottom <= innerHeight &&
    [alertBounds.top + 1, alertBounds.bottom - 1].every(y => connectionError.contains(document.elementFromPoint(alertCenterX, y))),
  'the entire Server diagnostic can be scrolled into the viewport and is free of clipping');
  set('connection-installation',bitbucketInstallation); set('connection-token','bitbucket-retry-token');
  click('connection-submit');
  await until(()=>!connectionDialog.open && connections[0]?.id === bitbucketId, 'retry in the same dialog saves the Bitbucket connection');
  const bitbucketRow = by('connection-rows').querySelector(`[data-connection="${bitbucketId}"]`);
  check(bitbucketRow?.querySelector('.connection-info > code')?.textContent === bitbucketInstallation &&
    by('connection-result').textContent === 'Connection verified and saved.' &&
    connectionError.hidden, 'a successful retry renders the corrected connection and clears the error');
  [...bitbucketRow.querySelectorAll('button')].find(button=>button.textContent === 'Remove').click();
  click('confirm-remove-connection');
  await until(()=>!by('remove-connection-dialog').open && connections.length === 0, 'remove the disposable Bitbucket connection');
  click('add-connection'); await until(()=>connectionDialog.open,'GitHub token entry');
  set('connection-name','Team'); set('connection-token','fixture-token'); click('connection-submit');
  await until(()=>!by('connection-dialog').open && connections.length===1,'save connection');
  click('dismiss-connection');
  check(!by('connection-result').checkVisibility() && by('connection-rows').children.length===1,'dismiss connection notification and retain saved connection');
  [...by('connection-rows').querySelectorAll('button')].find(b=>b.textContent==='Git access').click();
  set('git-access-url',rows[0].cloneUrl); click('git-access-submit');
  await until(()=>by('git-access-list').textContent.includes(rows[0].cloneUrl),'exact Git grant');
  click('dismiss-git-access');
  check(!by('git-access-result').checkVisibility() && by('git-access-list').textContent.includes(rows[0].cloneUrl),'dismiss Git access notification and retain grant');
  click('close-git-access'); check(document.activeElement.textContent==='Git access','restore focus to updated connection');
  const replaceToken = [...by('connection-rows').querySelectorAll('button')].find(button => button.textContent === 'Replace token');
  check(!!replaceToken, 'saved connection offers token replacement');
  replaceToken.click();
  check(by('replace-token-dialog').open && by('replace-token-account').textContent.includes('fixture'), 'token replacement shows the saved account');
  set('replace-token-value','replacement-token'); click('replace-token-submit');
  await until(()=>!by('replace-token-dialog').open && calls.includes('replace_connection_token'),'token replacement');
  check(connections[0].gitRepositories.includes(rows[0].cloneUrl) && document.activeElement.textContent === 'Replace token','token replacement retains grants and restores focus');
  click('add-connection'); await until(()=>by('connection-dialog').open,'second Connections token entry');
  set('connection-name','Another account'); set('connection-token','fixture-token'); click('connection-submit');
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
  check(by('import-query').disabled && by('import-rows').querySelector('input[value=a]').disabled &&
    by('select-import-matches').disabled && by('deselect-import-matches').disabled,'freeze reviewed candidates and match actions');
  const previousConnection = by('import-connection').value;
  set('import-connection',previousConnection === 'auth' ? 'other' : 'auth','change');
  const lateReview = pendingReview; pendingReview = null; lateReview({token:'discarded',rows:[]});
  await until(()=>calls.includes('cancel_import_review'),'discard stale review on connection change');
  check(by('import-review').hidden && by('import-count').textContent==='0 selected','different connection resets import');
  click('discover-repositories'); await until(()=>by('import-rows').children.length===3,'second discovery');
  by('import-rows').querySelector('input[value=a]').click();
  set('import-query','other/'); click('select-import-matches');
  check(by('import-count').textContent==='2 selected','selection across searches');
  check(by('import-rows').querySelector('input[value=blocked]').disabled,'managed repository is unselectable');
  by('deselect-import-matches').focus();
  await pressKey('Enter');
  check(by('import-count').textContent==='1 selected' && !by('import-rows').querySelector('input[value=b]').checked,
    'deselecting matches clears the visible selection');
  check(document.activeElement === by('select-import-matches'),'Deselect moves focus to the now-available Select action');
  set('import-query','team/');
  check(by('import-rows').querySelector('input[value=a]').checked,'the hidden selection survives deselecting matches');
  set('import-query','other/'); click('select-import-matches');
  click('review-import');
  await until(()=>by('import-error').textContent.includes('distinct local IDs'),'duplicate local destinations refused');
  const localId = id => by('import-rows').querySelector('input[data-import-id="' + id + '"]');
  const rename = (id, value) => {
    const input = localId(id);
    input.value = value;
    input.dispatchEvent(new Event('input',{bubbles:true}));
  };
  rename('b','other-api');
  set('import-query','team/'); rename('a','team-api');
  set('import-query','other/');
  check(localId('b').value==='other-api','filtering preserves edited local IDs');
  click('review-import'); await until(()=>!by('import-review').hidden,'review renamed mappings');
  for (const [index, id] of ['team-api','other-api'].entries()) {
    const reviewed = by('import-destinations').children[index].textContent;
    check(reviewed.includes('D:/bare/' + id + '.git') && reviewed.includes(rows[index].cloneUrl),'local destination retains its reviewed provider origin');
  }
  const accountName = by('import-connection').selectedOptions[0].textContent;
  check(by('import-review-caption').textContent.includes('saves Git access') &&
    by('import-review-caption').textContent.includes(accountName) &&
    by('import-review-caption').textContent.includes('revoke'), 'review names the persistent Git grant and account');
  check(document.activeElement===by('back-import'),'review keyboard focus');
  click('back-import'); check(document.activeElement===by('import-query'),'restore search focus');
  check(by('import-query').value==='other/' && by('import-count').textContent==='2 selected' && localId('b').value==='other-api','back retains selection and local IDs');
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
  check(by('import-outcomes').children.length===2 && by('import-outcomes').textContent.includes('other-api') && by('import-feedback').textContent.includes('2 of 2'),'resumed results retain local IDs');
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
  click('add-worktree');
  const onlyBranch = () => by('add-branches').querySelector('input[data-repository-id="api"]');
  await until(()=>onlyBranch(),'a sole managed repository is selected');
  onlyBranch().value = 'fast-forward';
  onlyBranch().dispatchEvent(new Event('input',{bubbles:true}));
  click('review-add');
  await until(()=>by('add-review-source').textContent.includes('bbbbbbbbbbbb'),'fast-forward shows the previous tip');
  click('edit-add-review');
  await until(()=>!by('add-local-only').disabled,'offline option ready');
  click('add-local-only');
  click('review-add');
  await until(()=>by('add-review-source').textContent.includes('Offline'),'local branch review');
  click('edit-add-review');
  await until(()=>!by('add-local-only').disabled,'switch back to origin');
  click('add-local-only');
  onlyBranch().value = 'feature/new';
  onlyBranch().dispatchEvent(new Event('input',{bubbles:true}));
  click('review-add');
  await until(()=>by('add-summary').checkVisibility(),'new branch review');
  check(/new.*local|create.*local/i.test(by('add-review-source').textContent) && by('add-review-source').textContent.includes('HEAD'),
    'review explains that the new local branch starts at local HEAD');
  check(by('add-review-commit').textContent==='a'.repeat(40),'review shows pinned starting commit');
  const priorRefreshes=calls.filter(cmd=>cmd==='workspace_status').length;
  prCheckoutStatus = {rows:['api','existing'].map(id=>({id,branch:'main',folder:'D:/work/alpha/' + id,head:'abcdef',status:'clean'})),warnings:[]};
  delayedAddCatalog = Promise.withResolvers();
  click('confirm-add');
  await until(()=>calls.filter(cmd=>cmd==='workspace_status').length>priorRefreshes && by('worktree-list').getAttribute('aria-busy')==='false','worktree refresh after confirmation');
  const existingSelection = by('repository-rows').querySelector('[data-repository=existing] button');
  existingSelection.click();
  delayedAddCatalog.resolve([]);
  delayedAddCatalog = null;
  await new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve)));
  check(existingSelection.getAttribute('aria-pressed')==='true','a slow catalog response cannot override the user’s newer worktree selection');
  prCheckoutStatus = null;
  click('show-settings'); click('settings-operations');
  await until(()=>by('recovery-feedback').textContent.includes('Added api'),'worktree operation in Settings');
  click('dismiss-recovery');
  check(!by('recovery-feedback').checkVisibility() && document.activeElement===by('settings-operations'),'dismiss operation from Settings');
  click('show-workspaces'); by('workspace-list').querySelector('[data-workspace=alpha]').click();
  await until(()=>!by('detail-view').hidden && by('worktree-list').getAttribute('aria-busy')==='false', 'reopen added workspace');
  check(!by('add-result').checkVisibility(),'dismissed worktree notification stays closed');
  await checkBulkWorktreeAdds();
  prCheckoutStatus = checkoutStatus('main',10);
  click('refresh');
  await until(()=>by('worktree-list').getAttribute('aria-busy')==='false' && by('repository-rows').textContent.includes('main'),
    'previous local main observation');
  click('pr-tab'); await until(()=>!by('pr-inspect').disabled,'inspection action');
  check(!calls.includes('inspect_workspace_pull_requests'),'offline local refresh');
  click('pr-inspect'); await until(()=>by('pr-rows').textContent.includes('#25'),'request results');
  check(by('pr-rows').querySelector('time')?.dateTime && by('pr-rows').textContent.includes('Checkout missing'),'per-repository observations');
  const [repo, missing, noMatch] = by('pr-rows').children;
  check(noMatch.querySelector('time')?.dateTime === new Date(0).toISOString(), 'a zero observation timestamp is displayed');
  check(repo.querySelectorAll('h3').length === 1, 'one heading per repository');
  const branchNote = repo.querySelector('.pr-branch-note');
  check(branchNote.hidden && !branchNote.textContent, 'the older local main snapshot does not describe the checkout after PR inspection');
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
  prCheckoutStatus = checkoutStatus('later-local',30);
  click('refresh');
  await until(()=>!branchNote.hidden && branchNote.textContent.includes('now on later-local'), 'a newer checkout observation updates the PR branch note');
  check(by('pr-rows').textContent.includes('#25'), 'a newer local checkout observation keeps the PR results');
  pendingPR = true; click('pr-inspect');
  await until(()=>typeof pendingPR==='function','pending refresh');
  pendingStatus=true; click('refresh');
  await until(()=>typeof pendingStatus==='function','parallel local refresh');
  check(branchNote.hidden && !branchNote.textContent && by('pr-rows').textContent.includes('#25'),
    'a pending local refresh clears the branch note while retaining PR results');
  const localDone = pendingStatus; pendingStatus=null; localDone({rows:[],warnings:[]});
  await until(()=>by('worktree-list').getAttribute('aria-busy')==='false','independent local completion');
  check(by('pr-inspect').disabled && by('pr-rows').textContent.includes('#25'),'retain shown PR snapshot during local refresh');
  prCheckoutStatus = null;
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
  credentialStorageLimitation = storageLimitation;
  const saves = calls.filter(command=>command==='save_connection').length;
  click('clone-add-connection');
  check(!by('connection-dialog').open, 'Clone does not open token entry without credential storage');
  await until(()=>by('clone-account-message').textContent === storageLimitation,'Clone explains unavailable credential storage');
  check(by('clone-dialog').open && calls.filter(command=>command==='save_connection').length === saves, 'Clone remains open without sending a token');
  credentialStorageLimitation = null;
  click('clone-add-connection'); await until(()=>by('clone-dialog').open && by('connection-dialog').open,'setup overlays clone');
  click('cancel-connection');
  check(!by('connection-dialog').open && by('clone-source').value.includes('enterprise.example') && by('clone-id').value==='my-private-copy','cancel preserves clone details');
  click('clone-add-connection'); await until(()=>by('connection-dialog').open,'Clone token entry');
  set('connection-name','Enterprise'); set('connection-installation','https://enterprise.example');
  set('connection-token','fixture-token'); click('connection-submit');
  await until(()=>!by('connection-dialog').open && !by('clone-dialog').open && usedCloneAccount==='enterprise','inline verify-and-save continues the original clone');
  check(by('repositories-view').checkVisibility(),'clone stayed in Repositories');
  orphanedConnection = 'removed';
  click('show-workspaces'); click('show-repositories');
  const reassign = () => by('catalog-rows').querySelector('[data-reassign]');
  await until(()=>reassign()?.checkVisibility(), 'removed connection reassignment action');
  reassign().click();
  await until(()=>by('reassign-dialog')?.open && !by('reassign-account').disabled,'repository reassignment review');
  check(by('reassign-origin').textContent === rows[0].cloneUrl,'exact managed origin');
  set('reassign-account','other','change');
  click('authorize-reassignment');
  await until(()=>!by('confirm-reassignment').disabled, 'separate authorized grant');
  const reassignmentAccounts = Promise.withResolvers();
  nextConnectionReads.push(reassignmentAccounts);
  click('confirm-reassignment');
  await until(()=>!nextConnectionReads.length && !by('reassign-dialog').open && !reassign() && orphanedConnection === 'other',
    'repository reassignment succeeded and refresh awaits connections');
  click('show-repositories');
  const repositoryFilter = by('repository-filter');
  repositoryFilter.focus();
  await until(()=>!by('recheck-repositories').disabled,'new catalog request completed after reassignment');
  reassignmentAccounts.resolve(connections.slice());
  await new Promise(resolve=>setTimeout(resolve,0));
  check(document.activeElement === repositoryFilter && !by('catalog-state').textContent.includes('now uses'),
    'superseded reassignment refresh cannot restore its feedback or move focus');

  check(!calls.includes('begin_advisory_scan'),'navigation does not start advisory scans');
  const catalogCount = by('repository-count').textContent;
  click('storage-advisory-check');
  await until(()=>by('storage-advisory-rows').children.length===2,'bare storage advisory rows');
  check(by('storage-advisory-rows').textContent.includes('D:/bare/manual.git') &&
    by('storage-advisory-rows').textContent.includes('Origin changed') &&
    by('repository-count').textContent===catalogCount &&
    !by('catalog-rows').textContent.includes('manual.git'),'advisories preserve the managed repository list');

  click('show-workspaces');
  await until(()=>by('workspace-list').querySelector('[data-workspace=alpha]'),'saved Alpha workspace');
  by('workspace-list').querySelector('[data-workspace=alpha]').click();
  await until(()=>by('workspace-title').textContent==='Alpha' && !by('workspace-advisory-check').disabled &&
    by('workspace-advisory-check').getAttribute('aria-disabled')!=='true','Alpha advisory action');
  click('workspace-advisory-check');
  await until(()=>pendingAdvisory,'pending advisory scan');
  by('workspace-advisory-cancel').focus();
  pendingStatus = true;
  click('refresh');
  await until(()=>typeof pendingStatus==='function','same-workspace refresh before the advisory returns');
  check(canceledAdvisory===pendingAdvisory.id && document.activeElement===by('workspace-advisory-check'),
    'refresh cancels the advisory and preserves focus in the visible panel');
  pendingAdvisory.resolve({advisories:[{kind:'unmanaged_clone',path:'D:/work/alpha/stale'}],capped:false,inaccessible:false});
  await new Promise(resolve => setTimeout(resolve, 0));
  check(!by('workspace-advisory-rows').children.length,'an advisory reply cannot appear during workspace verification');
  const refreshAlpha = pendingStatus;
  pendingStatus = null;
  refreshAlpha({rows:[],warnings:[]});
  await until(()=>by('workspace-advisory-check').getAttribute('aria-disabled')!=='true','advisory action restored after refresh');
  pendingAdvisory = null;
  click('workspace-advisory-check');
  await until(()=>pendingAdvisory,'pending advisory scan before navigation');
  click('workspace-back');
  await until(()=>by('workspace-list').querySelector('[data-workspace=beta]'),'saved Beta workspace');
  by('workspace-list').querySelector('[data-workspace=beta]').click();
  await until(()=>by('workspace-title').textContent==='Beta' && !by('workspace-advisory-check').disabled,'Beta advisory action');
  await until(()=>by('workspace-detail-count').textContent==='0 worktrees','workspace displays a zero worktree count');
  check(canceledAdvisory===pendingAdvisory.id,'workspace navigation cancels the current advisory request');
  pendingAdvisory.resolve({advisories:[{kind:'unmanaged_clone',path:'D:/work/alpha/stale'}],capped:false,inaccessible:false});
  click('workspace-advisory-check');
  await until(()=>by('workspace-advisory-rows').children.length===2,'current workspace advisory rows');
  check(by('workspace-advisory-rows').textContent.includes('D:/work/beta/other') &&
    by('workspace-advisory-rows').textContent.includes('Branch review') &&
    !by('workspace-advisory-rows').textContent.includes('alpha/stale') &&
    by('workspace-advisory-status').textContent.includes('scan limit') &&
    by('workspace-advisory-status').textContent.includes('could not be checked') &&
    by('repository-rows').children.length===0,'advisories preserve worktree rows and show incomplete checks');
  check(document.documentElement.scrollWidth <= window.innerWidth+1,'advisories fit the viewport');

  failAdvisoryWorkspaceStatus = true;
  click('refresh');
  await until(()=>by('status-warning').checkVisibility(),'workspace registry failure');
  check(by('workspace-advisories').hidden && by('workspace-advisory-rows').children.length===0,
    'workspace status failure clears and hides advisory results');
  failAdvisoryWorkspaceStatus = false;

  driftRecoveryFixture = 'paths';
  click('workspace-back');
  await until(()=>by('workspace-list').querySelector('[data-locate-workspace=alpha]:enabled'),'Locate original workspace action');
  by('workspace-list').querySelector('[data-locate-workspace=alpha]').click();
  await until(()=>by('drift-recovery-dialog').open && by('drift-recovery-facts').textContent.includes('D:/moved/alpha'),'original folder review');
  check(by('drift-recovery-facts').textContent.includes('Original directory verified') &&
    by('drift-recovery-confirm').checkVisibility(),'verified original location offers explicit confirmation');
  const reviewFacts = by('drift-recovery-facts');
  const reviewStatus = by('drift-recovery-review-status');
  const inReviewViewport = id => {
    const bounds = by(id).getBoundingClientRect();
    const dialogBounds = by('drift-recovery-dialog').getBoundingClientRect();
    return bounds.height > 0 && bounds.top >= Math.max(0, dialogBounds.top) &&
      bounds.bottom <= Math.min(window.innerHeight, dialogBounds.bottom);
  };
  check(reviewStatus.getAttribute('role') === 'status' && !reviewStatus.hidden &&
    reviewStatus.textContent === 'Review ready.', 'long reviews announce completion in a persistent status region');
  check(reviewFacts.clientHeight > 0 && reviewFacts.scrollHeight > reviewFacts.clientHeight && reviewFacts.tabIndex === 0 &&
    inReviewViewport('drift-recovery-confirm'), 'long review evidence scrolls independently of confirmation');
  reviewFacts.scrollTop = reviewFacts.scrollHeight;
  check(reviewFacts.scrollTop > 0 && inReviewViewport('drift-recovery-confirm'), 'confirmation stays visible after scrolling review evidence');
  click('drift-recovery-confirm');
  await until(()=>by('drift-recovery-error').textContent.includes('interrupted'),'interrupted repair stays visible');
  check(inReviewViewport('drift-recovery-error') && inReviewViewport('drift-recovery-close'),
    'interrupted repair feedback remains visible next to the close action');
  await until(()=>by('drift-recovery-resume-hint')?.checkVisibility() &&
    by('drift-recovery-resume-hint').textContent.includes('Operations and recovery'),
    'a confirmed pending journal explains where to resume the interrupted repair');
  click('drift-recovery-close');
  click('show-settings');
  click('settings-operations');
  await until(()=>by('operation-list').querySelector('[data-workflow=repair]'),'pending repair is listed');
  by('operation-list').querySelector('[data-workflow=repair]').click();
  await until(()=>by('recovery-feedback').textContent.includes('Recovered workspace location'),'repair resume finishes');
  click('show-workspaces');
  await until(()=>by('workspace-list').textContent.includes(relocatedAlpha.folder),'relocated workspace list refreshes');
  by('workspace-list').querySelector('[data-workspace=alpha]').click();
  await until(()=>by('detail-view').checkVisibility() && by('workspace-title').textContent==='Alpha' &&
    by('workspace-path').textContent===relocatedAlpha.folder, 'relocated Alpha opens at its saved destination');
  click('workspace-advisory-check');
  await until(()=>by('workspace-advisory-status').textContent.includes('No unmanaged Git directories found.'),
    'relocated Alpha advisory is bound to its saved destination');
  click('workspace-back');
  await until(()=>by('workspace-list').querySelector('[data-workspace=beta]'),'Beta remains available after opening relocated Alpha');
  by('workspace-list').querySelector('[data-workspace=beta]').click();
  await until(()=>by('review-missing-checkout').checkVisibility() && !by('review-missing-checkout').disabled,'missing checkout action');
  const checkoutOpener = by('review-missing-checkout');
  checkoutOpener.focus();
  click('review-missing-checkout');
  await until(()=>by('drift-recovery-facts').textContent.includes('Resolve the locked Git registration.'),'missing checkout review');
  check(by('drift-recovery-facts').textContent.includes('Uncommitted files') &&
    by('drift-recovery-confirm').hidden &&
    by('drift-recovery-dialog').scrollWidth<=by('drift-recovery-dialog').clientWidth+1,'checkout review explains lost files and fits the viewport');
  click('drift-recovery-close');
  await until(()=>document.activeElement===checkoutOpener,'closing a review restores its available opener');
  releaseFixture = true;
  click('review-missing-checkout');
  await until(()=>by('review-checkout-release'),'release requires its own review');
  click('review-checkout-release');
  await until(()=>by('checked-missing-checkout'),'verify release evidence');
  check(by('drift-recovery-confirm').disabled && by('drift-recovery-facts').textContent.includes('.bearforge-released/fixture'),
    'release requires checking for a moved checkout and shows the preservation path');
  by('checked-missing-checkout').scrollIntoView({block:'nearest'});
  click('checked-missing-checkout');
  check(!by('drift-recovery-confirm').disabled && by('drift-recovery-confirm').getBoundingClientRect().bottom <= innerHeight,
    'release confirmation remains reachable');
  click('drift-recovery-close');
  releaseFixture = false;
  recreateCheckoutFixture = true;
  click('show-attention');
  checkoutOpener.focus();
  click('review-missing-checkout');
  await until(()=>by('drift-recovery-confirm').checkVisibility() && !by('drift-recovery-confirm').disabled,
    'verified checkout repair from Needs attention');
  click('drift-recovery-confirm');
  await until(()=>recreatedCheckoutObserved && !by('drift-recovery-dialog').open &&
    by('worktree-list').getAttribute('aria-busy')==='false', 'checkout repair and local refresh completed');
  check(by('show-all').getAttribute('aria-pressed')==='true' && by('detail-title').textContent==='api' &&
    by('repository-rows').querySelector('[data-repository=api] button').getAttribute('aria-pressed')==='true',
    'repair switches to All and keeps the repaired checkout selected');
  check(!checkoutOpener.checkVisibility() && document.activeElement===by('workspace-title'),
    'focus stays on the workspace heading after checkout recovery removes its opener');

  checkoutRecreated = false;
  recreatedCheckoutObserved = false;
  click('refresh');
  await until(()=>checkoutOpener.checkVisibility() && !checkoutOpener.disabled,'checkout review for a second repair');
  click('review-missing-checkout');
  await until(()=>by('drift-recovery-confirm').checkVisibility() && !by('drift-recovery-confirm').disabled,'second repair review ready');
  delayedRepairCatalog = Promise.withResolvers();
  delayedRepairStorage = Promise.withResolvers();
  delayedRepairStatus = Promise.withResolvers();
  click('drift-recovery-confirm');
  const otherWorktree = () => by('repository-rows').querySelector('[data-repository=other] button');
  await until(()=>!by('drift-recovery-dialog').open && recreatedCheckoutObserved && otherWorktree(),
    'checkout status starts while catalog and storage follow-up reads are pending');
  check(checkoutOpener.disabled || !checkoutOpener.checkVisibility(),'old checkout repair cannot start before the next status result');
  otherWorktree().click();
  click('show-attention');
  delayedRepairStatus.resolve();
  delayedRepairStatus = null;
  await until(()=>by('worktree-list').getAttribute('aria-busy')==='false','new checkout status completes');
  check(by('show-attention').getAttribute('aria-pressed')==='true' && by('detail-title').textContent==='other',
    'repair status does not replace a newer worktree selection or filter');
  click('workspace-back');
  await until(()=>by('workspace-list').querySelector('[data-workspace=beta]'),'Beta can be reopened during slow catalog and storage reads');
  by('workspace-list').querySelector('[data-workspace=beta]').click();
  await until(()=>by('detail-view').checkVisibility() && otherWorktree() &&
    by('worktree-list').getAttribute('aria-busy')==='false','later visit to the same workspace');
  otherWorktree().click();
  delayedRepairCatalog.resolve([]);
  delayedRepairStorage.resolve({kind:'verified',folder:'D:/bare'});
  delayedRepairCatalog = delayedRepairStorage = null;
  await new Promise(resolve => setTimeout(resolve, 0));
  check(by('detail-title').textContent==='other','background reads preserve selection after leaving and reopening the same workspace');
  recreateCheckoutFixture = false;

  successfulRelocationFixture = true;
  recoveredAlpha = false;
  click('workspace-back');
  const locateAlpha = () => by('workspace-list').querySelector('[data-locate-workspace=alpha]:enabled');
  await until(()=>locateAlpha(),'Locate original action for a successful initial relocation');
  const locateOpener = locateAlpha();
  locateOpener.focus();
  locateOpener.click();
  await until(()=>by('drift-recovery-confirm').checkVisibility() && !by('drift-recovery-confirm').disabled,
    'initial relocation is ready to confirm');
  click('drift-recovery-confirm');
  await until(()=>!by('drift-recovery-dialog').open && by('workspace-list').textContent.includes(relocatedAlpha.folder) &&
    !by('workspace-list').querySelector('[data-locate-workspace=alpha]'), 'successful relocation removes its Locate opener');
  check(!locateOpener.isConnected && document.activeElement===by('workspaces-title'),
    'focus stays on the workspace library heading when relocation replaces its card');
  successfulRelocationFixture = false;

  driftRecoveryFixture = 'catalog-ready';
  const initialHealth = Promise.withResolvers();
  nextRepositoryHealthRead = initialHealth;
  click('show-repositories');
  const visibleCatalogActions = () => [...by('catalog-rows').querySelectorAll('a[data-workspace-id], [data-reassign], [data-review-backup]')]
    .filter(action => action.checkVisibility() && !action.disabled && action.getAttribute('aria-disabled') !== 'true' && !action.closest('[inert]'));
  const checkingHealth = () => by('catalog-health-status').textContent.includes('Checking repository health') && !nextRepositoryHealthRead;
  await until(()=>checkingHealth() && by('repository-count').textContent==='2' && visibleCatalogActions().length===3,
    'saved catalog rows and links are ready while repository health is pending');
  check(by('catalog-rows').getAttribute('aria-busy')==='false' && !by('catalog-rows').querySelector('.catalog-issue'),
    'saved rows are usable while health evidence is still unavailable');
  set('repository-filter','tools');
  check(by('repository-count').textContent==='1 of 2' && by('catalog-rows').textContent.includes('tools'),
    'saved rows can be filtered during the health check');
  initialHealth.resolve(repositoryHealth());
  await until(()=>!checkingHealth() && by('catalog-rows').querySelector('[data-review-backup=tools]') &&
    by('catalog-rows').textContent.includes(bareMissing.message),'completed health check adds the tool repository diagnosis');
  check(by('repository-filter').value==='tools' && by('repository-count').textContent==='1 of 2',
    'repository health results preserve the active filter');
  const rebuildButton = by('catalog-rows').querySelector('[data-rebuild=tools]');
  check(rebuildButton && !by('catalog-rows').querySelector('[data-rebuild=api]'),'only unused missing storage can be rebuilt');
  rebuildButton.focus();
  rebuildButton.click();
  await until(()=>by('rebuild-confirmation').checkVisibility(), 'missing repository rebuild review');
  check(by('confirm-clone').disabled && by('clone-review-destination').textContent === 'D:/bare/tools.git', 'rebuild destination and history warning');
  const rebuildActionsVisible = () => by('cancel-clone').getBoundingClientRect().top >= 0 &&
    by('confirm-clone').getBoundingClientRect().bottom <= innerHeight;
  check(rebuildActionsVisible(), 'rebuild actions are visible when the review opens');
  by('rebuild-checked').scrollIntoView({ block: 'nearest' });
  click('rebuild-checked');
  check(!by('confirm-clone').disabled && rebuildActionsVisible() &&
    by('clone-dialog').scrollWidth <= by('clone-dialog').clientWidth + 1, 'rebuild confirmation fits after scrolling to the warning');
  click('cancel-clone');
  await until(()=>document.activeElement===rebuildButton,'return to rebuild opener');
  set('repository-filter','');
  await until(()=>visibleCatalogActions().length===4 && by('storage-advisory-check').checkVisibility(),
    'verified storage and current catalog actions before registry loss');

  const stagedHealth = Promise.withResolvers();
  const stagedConnections = Promise.withResolvers();
  nextRepositoryHealthRead = stagedHealth;
  nextConnectionReads.push(stagedConnections);
  const currentReassign = () => by('catalog-rows').querySelector('[data-reassign=api]');
  const initialReassign = currentReassign();
  initialReassign.focus();
  click('recheck-repositories');
  await until(()=>checkingHealth() && document.activeElement === by('catalog-rows'),'temporarily absent Reassign action falls back to the catalog');
  check(!currentReassign() && by('catalog-rows').querySelector('[data-review-backup=tools]') &&
    by('catalog-rows').textContent.includes('Previous health check.'),
    'recheck keeps the previous bare diagnosis and backup review, labelled as previous');
  stagedConnections.resolve(connections.slice());
  await until(()=>currentReassign() && document.activeElement === currentReassign(),
    'connection refresh restores focus to the same Reassign action');
  currentReassign().click();
  await until(()=>by('reassign-dialog').open,'focused Reassign opens the review while health is pending');
  const dialogOpener = currentReassign();
  stagedHealth.resolve(repositoryHealth());
  await until(()=>!checkingHealth() && !dialogOpener.isConnected,'health renders a replacement Reassign opener');
  check(!by('catalog-rows').textContent.includes('Previous health check.'),'completed health replaces previous evidence');
  click('cancel-reassignment');
  check(document.activeElement === currentReassign(),'cancel restores focus to the current Reassign button');

  const shiftedHealth = Promise.withResolvers();
  const longCatalog = Array.from({length:30}, (_,index)=>({id:'sample-'+index,workspaceCount:1,workspaces:[workspaces[0]]}));
  nextCatalogRows = longCatalog;
  nextRepositoryHealthRead = shiftedHealth;
  click('recheck-repositories');
  await until(()=>checkingHealth() && by('repository-count').textContent==='30','saved rows for a scrolled catalog');
  const focusedLink = () => by('catalog-rows').querySelector('[data-repository-id=sample-20] a');
  focusedLink().scrollIntoView({block:'nearest'});
  focusedLink().focus({preventScroll:true});
  const initialScroll = by('catalog-rows').scrollTop;
  const oldLink = focusedLink();
  shiftedHealth.resolve(longCatalog.map((entry,index)=>index < 20 ? {...entry,issue:bareMissing} : entry));
  await until(()=>!oldLink.isConnected && focusedLink() === document.activeElement,'health keeps the focused workspace link');
  const bounds = focusedLink().getBoundingClientRect();
  check(by('catalog-rows').scrollTop > initialScroll &&
    focusedLink().contains(document.elementFromPoint(bounds.left + bounds.width/2, bounds.top + bounds.height/2)),
    'the focused link stays visible after preceding rows grow with health warnings');
  click('recheck-repositories');
  await until(()=>visibleCatalogActions().length===4 && !by('recheck-repositories').disabled,'return to the sample catalog');

  const linkedHealth = Promise.withResolvers();
  const earlierConnections = Promise.withResolvers();
  const newerConnections = Promise.withResolvers();
  nextRepositoryHealthRead = linkedHealth;
  nextConnectionReads.push(earlierConnections,newerConnections);
  click('recheck-repositories');
  await until(()=>checkingHealth() && nextConnectionReads.length===1,'the first connection snapshot is pending');
  earlierConnections.resolve(connections.slice());
  await until(()=>currentReassign(),'the initial connection snapshot is applied');
  linkedHealth.resolve(repositoryHealth().map(entry=>entry.id==='tools' ? {...entry,connectionId:'newly-saved'} : entry));
  await until(()=>!nextConnectionReads.length && !checkingHealth(),'a new connection ID triggers a fresh lookup');
  const toolsReassign = () => by('catalog-rows').querySelector('[data-reassign=tools]');
  check(!toolsReassign(),'the older connection snapshot cannot mark a newly seen connection missing');
  newerConnections.resolve([...connections,{id:'newly-saved'}]);
  await new Promise(resolve=>setTimeout(resolve,0));
  check(!toolsReassign(),'fresh connection evidence keeps the valid connection off the reassignment list');

  const transientHealth = Promise.withResolvers();
  nextRepositoryHealthRead = transientHealth;
  click('recheck-repositories');
  await until(()=>checkingHealth() && currentReassign(),'Reassign is usable while repository health is checked');
  currentReassign().click();
  await until(()=>by('reassign-dialog').open,'Reassign opens before a transient health failure');
  transientHealth.reject({code:'workspace_task',message:'Health task interrupted.'});
  await until(()=>by('catalog-health-status').textContent.includes('Health task interrupted.'),'transient health failure is explained');
  check(by('reassign-dialog').open && by('repository-count').textContent==='2' && !by('catalog-error').checkVisibility(),
    'a transient health failure preserves the saved catalog and open review');
  click('cancel-reassignment');

  const changedCatalog = Promise.withResolvers();
  nextRepositoryHealthRead = changedCatalog;
  click('recheck-repositories');
  by('catalog-rows').querySelector('[data-reassign]').click();
  await until(()=>by('reassign-dialog').open,'reassignment opens during catalog recheck');
  changedCatalog.resolve([{id:'api',workspaceCount:0,issue:storageMissing}]);
  await until(()=>!by('reassign-dialog').open && by('repository-count').textContent==='1','new catalog closes obsolete reassignment');
  check(!by('catalog-storage-issue').checkVisibility() && !by('review-catalog-storage-backup').checkVisibility(),
    'verified storage is authoritative when the earlier catalog saw a missing root');
  click('recheck-repositories');
  await until(()=>visibleCatalogActions().length===4,'rechecked catalog before registry loss');

  const olderHealth = Promise.withResolvers();
  nextRepositoryHealthRead = olderHealth;
  click('recheck-repositories');
  await until(checkingHealth,'older repository health check is pending');
  click('show-repositories');
  await until(()=>!checkingHealth() && visibleCatalogActions().length===4,'new catalog health check completes');
  olderHealth.reject(registryMissing);
  await new Promise(resolve=>setTimeout(resolve,0));
  check(!by('catalog-error').checkVisibility() && visibleCatalogActions().length===4,
    'a superseded health failure cannot clear the newer catalog');

  const failedHealth = Promise.withResolvers();
  nextRepositoryHealthRead = failedHealth;
  click('recheck-repositories');
  await until(()=>checkingHealth() && by('catalog-rows').getAttribute('aria-busy')==='false' && by('storage-advisory-check').checkVisibility(),
    'the saved catalog loads before the failed health check');
  nextStorageAdvisory = Promise.withResolvers();
  click('storage-advisory-check');
  await until(()=>nextStorageAdvisory.id,'storage advisory started before the registry failure');
  by('storage-advisory-cancel').focus();
  driftRecoveryFixture = 'registry';
  failedHealth.reject(registryMissing);
  const catalogFailure = () => by('catalog-error-message').textContent===registryMissing.message &&
    by('catalog-rows').getAttribute('aria-busy')==='false';
  await until(()=>catalogFailure() && by('storage-advisories').hidden && canceledAdvisory===nextStorageAdvisory.id,
    'registry failure hides storage advisories and cancels the active scan before retry');
  check(document.activeElement === by('retry-repositories'),'hidden advisory moves focus to Retry');
  nextStorageAdvisory.resolve({advisories:[{kind:'unregistered_bare',path:'D:/bare/stale.git'}],capped:false,inaccessible:false});
  nextStorageAdvisory = null;
  check(by('retry-repositories').checkVisibility(),'catalog Retry remains available after registry loss');
  const staleActions = visibleCatalogActions().length;
  set('repository-filter','api');
  const staleFilteredActions = visibleCatalogActions().length;
  set('repository-filter','');
  click('retry-repositories');
  const failedCatalog = () => catalogFailure() && by('storage-advisories').hidden;
  await until(failedCatalog,'a retry against the missing registry also hides storage advisories');
  click('review-catalog-registry-backup');
  await until(()=>by('drift-recovery-facts').textContent.includes('D:/backup/state.json'),'registry backup review');
  check(by('drift-recovery-confirm').hidden && by('drift-recovery-facts').textContent.includes('Review the operation journal'),
    'backup checks preserve pending operation evidence');
  click('drift-recovery-close');
  click('show-settings');
  click('settings-storage');
  await until(()=>by('storage-error').textContent===registryMissing.message &&
    by('review-storage-registry-backup').checkVisibility(),'Settings offers registry backup after the storage read fails');
  click('review-storage-registry-backup');
  await until(()=>by('drift-recovery-facts').textContent.includes('D:/backup/state.json'),'storage settings opens registry backup review');
  click('drift-recovery-close');

  click('show-repositories');
  await until(failedCatalog,'catalog still reports the missing registry before retry');
  driftRecoveryFixture = 'catalog-ready';
  click('retry-repositories');
  await until(()=>visibleCatalogActions().length===4 && !by('catalog-error').checkVisibility() &&
    by('storage-advisory-check').checkVisibility(),'Retry restores the catalog and verified-storage advisory');
  check(staleActions===0 && staleFilteredActions===0,'a failed catalog read clears stale workspace, reassignment and backup actions even after filtering');

  driftRecoveryFixture = 'empty-storage';
  click('recheck-repositories');
  await until(()=>by('repository-count').textContent==='0' && by('catalog-storage-issue').checkVisibility(),
    'unavailable saved storage is explained even with no repositories');
  check(by('catalog-storage-issue').textContent.includes(storageMissing.message) &&
    by('review-catalog-storage-backup').checkVisibility() && by('recheck-repositories').checkVisibility() &&
    by('storage-advisories').hidden,'empty catalog keeps storage backup and Check again controls available');
  await checkWorkspaceRootFlows();
  await checkWorkspaceRemoval();
  await report('passed');
}
window.addEventListener('DOMContentLoaded',()=>run().catch(error=>report(error.stack || String(error))));
