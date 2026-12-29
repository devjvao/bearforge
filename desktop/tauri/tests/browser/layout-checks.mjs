function rgbChannels(color) {
  return color.match(/[\d.]+/g).map(Number);
}

function relativeLuminance(channels) {
  const [red, green, blue] = channels.map(channel => {
    const srgb = channel / 255;
    return srgb <= 0.04045 ? srgb / 12.92 : ((srgb + 0.055) / 1.055) ** 2.4;
  });
  return 0.2126 * red + 0.7152 * green + 0.0722 * blue;
}

function contrastRatio(first, second) {
  const firstLuminance = relativeLuminance(first);
  const secondLuminance = relativeLuminance(second);
  return (Math.max(firstLuminance, secondLuminance) + 0.05) / (Math.min(firstLuminance, secondLuminance) + 0.05);
}

// Exercise the rendered layouts with enough real application rows to require scrolling.
export async function checkDesktopLayout({by, click, until, check, useResponses}) {
  const ids = Array.from({length:81}, (_, i) => 'repository-' + String(i).padStart(2,'0'));
  const workspace = {id:'alpha', name:'Alpha', folder:'D:/work/alpha', worktreeCount:ids.length};
  const longDetail = 'A tracked file changed. '.repeat(250);
  const responses = {
    list_workspaces: [workspace, ...ids.map(id => ({id, name:id, folder:'D:/work/' + id, worktreeCount:0}))],
    open_workspace: workspace,
    workspace_status: {rows:ids.map(id => ({id, status:'dirty', branch:'main', folder:workspace.folder + '/' + id, detail:longDetail})), warnings:[]},
    list_repository_catalog: ids.map(id => ({id, workspaceCount:1})),
    list_repositories: ids.map(id => ({id, workspaceCount:1})),
    begin_advisory_scan: 'layout-advisory',
    scan_path_advisories: {advisories:ids.map(id => ({kind:'unregistered_bare',path:'D:/bare/' + id + '.git'})),
      capped:false,inaccessible:false},
    list_connections: ids.map(id => ({id, name:id, provider:'github', installation:'https://github.com', account:'sample', gitRepositories:[]})),
    inspect_workspace_pull_requests: {workspaceId:workspace.id, rows:ids.map((repositoryId, i) => ({
      repositoryId, branch:'main', observedAt:1800000000,
      pullRequests:[{number:i + 1, title:'Change in ' + repositoryId, targetBranch:'release', state:'open', url:'https://github.com/acme/' + repositoryId + '/pull/' + (i + 1)}],
    }))},
  };
  useResponses(responses);

  function visibleAtCenter(element) {
    const rect = element.getBoundingClientRect();
    const visible = document.elementFromPoint(rect.left + rect.width / 2, rect.top + rect.height / 2);
    return rect.height > 0 && rect.width > 0 && element.contains(visible);
  }
  const page = by('page-content');
  const shellControls = [by('show-workspaces'), by('workspace-search'), by('show-settings')];

  function verifyScroll(scroller, target, fixedControls, movingHeading) {
    scroller.scrollTop = 0;
    const fixed = fixedControls.map(element => ({element, top:element.getBoundingClientRect().top}));
    const headingTop = movingHeading?.getBoundingClientRect().top;
    const label = movingHeading?.textContent || 'Repository catalog';
    check(scroller.scrollHeight > scroller.clientHeight + 1, label + ' is long enough to scroll');
    if (target.matches('button')) {
      target.focus();
      check(document.activeElement === target, label + ' last result can receive keyboard focus');
    } else {
      target.scrollIntoView({block:'center'});
    }
    check(scroller.scrollTop > 0 && visibleAtCenter(target), label + ' last result is reachable in its scroller');
    if (movingHeading) {
      const movement = headingTop - movingHeading.getBoundingClientRect().top;
      check(Math.abs(movement - scroller.scrollTop) < 1, label + ' heading scrolls with the page');
    }
    for (const {element,top} of fixed) {
      check(Math.abs(element.getBoundingClientRect().top - top) < 1 && visibleAtCenter(element),
        (element.id || element.textContent) + ' stays accessible while scrolling ' + label);
    }
    check(document.documentElement.scrollWidth <= innerWidth + 1 && document.documentElement.scrollHeight <= innerHeight + 1,
      label + ' keeps scrolling inside the shell at ' + innerWidth + '×' + innerHeight);
  }

  function verifyPage(list, heading, target) {
    page.focus({preventScroll:true});
    check(document.activeElement === page, heading.textContent + ' page is keyboard focusable');
    check(list.scrollHeight <= list.clientHeight + 1, list.id + ' expands to fit its rows');
    verifyScroll(page, target, shellControls, heading);
  }

  function clickInPage(id) {
    const button = by(id);
    button.scrollIntoView({block:'nearest'});
    check(visibleAtCenter(button), id + ' is reachable by scrolling the page');
    click(id);
  }

  click('show-repositories');
  const catalog = by('catalog-rows');
  await until(() => catalog.children.length === ids.length && !by('import-repositories').disabled, 'large repository catalog');
  const filter = by('repository-filter');
  const filterStyle = getComputedStyle(filter);
  const searchStyle = getComputedStyle(by('import-query'));
  for (const property of ['background-color', 'border-top', 'border-top-left-radius', 'padding-top', 'padding-inline-start']) {
    check(filterStyle.getPropertyValue(property) === searchStyle.getPropertyValue(property),
      'the repository filter uses the shared input ' + property);
  }
  const panelFill = rgbChannels(getComputedStyle(filter.closest('.panel')).backgroundColor);
  const filterFill = rgbChannels(filterStyle.backgroundColor);
  const [red, green, blue, alpha = 1] = rgbChannels(filterStyle.borderTopColor);
  const borderBackground = filterStyle.backgroundClip === 'border-box' ? filterFill : panelFill;
  const paintedBorder = [red, green, blue].map((channel, index) => channel * alpha + borderBackground[index] * (1 - alpha));
  for (const [surface, color] of [['catalog panel', panelFill], ['filter fill', filterFill]]) {
    const ratio = contrastRatio(paintedBorder, color);
    check(ratio >= 3, 'the repository filter border has at least 3:1 contrast against the ' + surface + ' (' + ratio.toFixed(2) + ':1)');
  }
  check(filter.type === 'search' && filter.labels[0]?.textContent === 'Filter repositories',
    'the repository filter retains its search type and accessible label');
  filter.focus({preventScroll:true});
  check(document.activeElement === filter && filter.tabIndex === 0, 'the repository filter can receive keyboard focus');
  filter.value = ids.at(-1);
  filter.dispatchEvent(new Event('input', {bubbles:true}));
  check(catalog.children.length === 1 && catalog.firstElementChild.querySelector('strong').textContent === ids.at(-1),
    'the repository filter finds the last repository by ID');
  filter.value = '';
  filter.dispatchEvent(new Event('input', {bubbles:true}));
  check(catalog.children.length === ids.length && document.activeElement === filter,
    'clearing the filter restores the catalog and preserves focus');
  catalog.focus();
  check(document.activeElement === catalog, 'repository catalog can receive keyboard scrolling');
  verifyScroll(catalog, catalog.lastElementChild.querySelector('strong'), [
    ...shellControls, by('repositories-title'), by('import-repositories'), by('clone-repository'), by('repository-library-heading'), filter,
  ]);
  check(page.scrollTop === 0, 'scrolling repository rows leaves the page at the top');

  if (innerHeight <= 560) {
    clickInPage('storage-advisory-check');
    const advisoryRows = by('storage-advisory-rows');
    await until(() => advisoryRows.children.length === ids.length, 'populated storage advisories at compact height');
    const advisories = advisoryRows.parentElement;
    catalog.scrollTop = 0;
    advisoryRows.lastElementChild.scrollIntoView({block:'center'});
    check(advisories.scrollTop > 0 && visibleAtCenter(advisoryRows.lastElementChild),
      'the last storage advisory is reachable at compact height');
    const lastCatalogName = catalog.lastElementChild.querySelector('strong');
    lastCatalogName.scrollIntoView({block:'center'});
    check(catalog.clientHeight >= catalog.lastElementChild.offsetHeight &&
      catalog.scrollTop > 0 && visibleAtCenter(lastCatalogName),
      'the last managed repository is reachable while compact advisories are open');
    check(shellControls.every(visibleAtCenter) && document.documentElement.scrollHeight <= innerHeight + 1,
      'compact repository scrolling keeps the shell accessible');

    const pendingScan = Promise.withResolvers();
    responses.scan_path_advisories = () => pendingScan.promise;
    responses.list_clone_operations = [{id:'paused-clone',repositoryId:'paused',canResume:true,detail:'Clone interrupted.'}];
    click('show-repositories');
    await until(() => by('open-clone-recovery').checkVisibility(), 'paused operation notice above the catalog');
    const status = by('storage-advisory-status');
    const checkCatalogAndFeedback = (feedback, message) => {
      feedback.scrollIntoView({block:'center'});
      check(visibleAtCenter(feedback), message + ' remains readable with a paused operation notice');
      const lastRepository = catalog.lastElementChild.querySelector('strong');
      lastRepository.scrollIntoView({block:'center'});
      check(visibleAtCenter(lastRepository), 'the last managed repository is reachable ' + message);
    };
    clickInPage('storage-advisory-check');
    await until(() => status.textContent.includes('Checking local folders'), 'compact advisory while checking');
    checkCatalogAndFeedback(status, 'while checking');
    pendingScan.resolve({advisories:[],capped:false,inaccessible:false});
    await until(() => status.textContent.includes('No bare repository advisories'), 'compact advisory with no findings');
    checkCatalogAndFeedback(status, 'with an empty result');

    const error = by('storage-advisory-error');
    responses.scan_path_advisories = async () => { throw Error('A folder could not be checked. '.repeat(45)); };
    clickInPage('storage-advisory-check');
    await until(() => error.textContent.includes('A folder could not be checked'), 'compact advisory error');
    error.scrollIntoView({block:'end'});
    const bottom = error.getBoundingClientRect().bottom;
    check(bottom <= innerHeight + 1 && bottom > advisories.getBoundingClientRect().top,
      'the end of a long advisory error is reachable (bottom ' + bottom + ', region top ' +
      advisories.getBoundingClientRect().top + ', region bottom ' + advisories.getBoundingClientRect().bottom + ')');
    const lastRepository = catalog.lastElementChild.querySelector('strong');
    lastRepository.scrollIntoView({block:'center'});
    check(visibleAtCenter(lastRepository) && shellControls.every(visibleAtCenter),
      'the catalog and shell remain reachable alongside a long advisory error');
    delete responses.list_clone_operations;
  }

  click('show-connections');
  const connections = by('connection-rows');
  await until(() => connections.children.length === ids.length, 'large account list');
  verifyPage(connections, by('connections-title'), connections.lastElementChild.querySelector('button:last-child'));

  click('show-repositories');
  await until(() => catalog.children.length === ids.length, 'return to the catalog from a scrolled page');
  check(page.scrollTop === 0 && visibleAtCenter(by('import-repositories')), 'catalog actions are visible after navigation');

  const cards = by('workspace-list');
  const demo = {id:'last-opened', name:'bearforge-demo-desktop', folder:'D:/Lab/bearforge-demo-desktop', worktreeCount:1};
  useResponses({...responses, list_workspaces:[demo], open_workspace:demo,
    workspace_status:{rows:[{id:'demo', branch:'main', status:'clean', folder:demo.folder + '/demo'}], warnings:[]}});
  click('show-workspaces');
  await until(() => cards.querySelector('[data-workspace=last-opened]'), 'saved demo workspace');
  cards.firstElementChild.click();
  await until(() => by('repository-rows').children.length === 1, 'opened demo workspace');
  if (innerWidth >= 1050) {
    const lastRow = by('repository-rows').lastElementChild.getBoundingClientRect();
    const panel = by('worktree-list').closest('section').getBoundingClientRect();
    check(panel.bottom - lastRow.bottom < 24, 'a short worktree table ends after its rows');
  }
  clickInPage('workspace-back');
  const feature = by('workspace-feature');
  const recent = by('last-opened');
  const openRecent = by('open-last-workspace');
  await until(() => recent.checkVisibility() && by('last-opened-name').textContent === demo.name, 'last opened card');
  check(!by('workspace-attention').checkVisibility(), 'clean workspace has no attention rows');
  const cardBounds = recent.getBoundingClientRect();
  const featureBounds = feature.getBoundingClientRect();
  check(feature.scrollHeight <= feature.clientHeight + 1 && feature.scrollWidth <= feature.clientWidth + 1,
    'Last opened has unnecessary overflow: ' + feature.scrollHeight + 'px of content in ' + feature.clientHeight + 'px');
  openRecent.scrollIntoView({block:'nearest'});
  check(cardBounds.bottom <= featureBounds.bottom + 1 && cardBounds.top >= featureBounds.top - 1 && visibleAtCenter(openRecent),
    'the entire Last opened card and its Open workspace action fit');

  responses.list_workspaces = [demo, ...responses.list_workspaces];
  useResponses(responses);
  click('show-workspaces');
  await until(() => cards.children.length === responses.list_workspaces.length, 'large workspace library');
  clickInPage('layout-list');
  verifyPage(cards, by('workspaces-title'), cards.lastElementChild);
  clickInPage('layout-grid');
  cards.querySelector('[data-workspace=alpha]').click();

  const table = by('worktree-list');
  const rows = by('repository-rows');
  await until(() => rows.children.length === ids.length, 'populated worktree table');
  check(visibleAtCenter(by('workspace-title')), 'opening a workspace starts at its heading');
  const lastWorktree = rows.lastElementChild.querySelector('button');
  verifyPage(table, by('workspace-title'), lastWorktree);
  lastWorktree.click();
  check(by('detail-title').textContent === ids.at(-1), 'last worktree selection updates the inspector');
  const details = by('repository-details');
  const description = by('detail-description');
  check(description.textContent === longDetail && details.scrollHeight <= details.clientHeight + 1,
    'selected worktree details expand on the page');
  description.scrollIntoView({block:'end'});
  const detailBottom = description.getBoundingClientRect().bottom;
  check(detailBottom <= innerHeight + 1 && detailBottom > page.getBoundingClientRect().top, 'end of the inspector is readable');

  clickInPage('pr-tab');
  await until(() => !by('pr-inspect').disabled, 'pull request inspection available');
  click('pr-inspect');
  const requests = by('pr-rows');
  await until(() => requests.children.length === ids.length, 'populated pull request results');
  verifyPage(requests, by('workspace-title'), requests.lastElementChild.querySelector('button'));

  clickInPage('workspace-back');
  await until(() => by('workspace-attention').checkVisibility() && cards.children.length === responses.list_workspaces.length,
    'workspace library with recent activity');
  verifyPage(cards, by('workspaces-title'), cards.lastElementChild);

  responses.list_clone_operations = ids.map(id => ({id, repositoryId:id, detail:'Clone was interrupted.', canResume:true}));
  responses.get_bare_storage = {kind:'verified', folder:'D:/bare/' + 'long-folder-name/'.repeat(450), detail:'Verified'};
  click('show-settings');
  await until(() => by('storage-detail').textContent === 'Verified', 'long storage path');
  check(visibleAtCenter(by('settings-title')), 'switching from a scrolled workspace library opens Settings at its heading');
  const storage = document.querySelector('.storage-details');
  verifyPage(storage, by('settings-title'), by('choose-storage'));

  clickInPage('settings-operations');
  await until(() => !by('refresh-operations').disabled, 'operations tab ready');
  const operations = by('operation-list');
  await until(() => operations.children.length === ids.length, 'large recovery list');
  verifyPage(operations, by('settings-title'), operations.lastElementChild.querySelector('button'));

  useResponses(null);
  clickInPage('settings-storage');
  click('show-workspaces');
  await until(() => cards.children.length === 2, 'restore the workflow fixture');
}
