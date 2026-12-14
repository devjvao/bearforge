import { connectionInput, providerNames } from './connections-session.mjs';
import { bindTokenRotationView } from './token-rotation-view.mjs';

function el(tag, text, cls) {
  const node = document.createElement(tag);
  if (cls) node.className = cls;
  if (text) node.textContent = text;
  return node;
}
function action(caption, handler) {
  const button = el('button', caption, 'button');
  button.type = 'button';
  button.addEventListener('click', handler);
  return button;
}

export function bindConnectionsView(e, session, checkCredentialStorage) {
  const rotation = bindTokenRotationView(e, session);
  const form = e['connection-form'];
  const dialog = e['connection-dialog'];
  const grants = e['git-access-dialog'];
  const remove = e['remove-connection-dialog'];
  const token = e['connection-token'];
  const provider = e['connection-provider'];
  const installation = e['connection-installation'];
  const username = e['connection-username'];
  const workspace = e['connection-workspace'];
  let displayedRows;
  let displayedGrantRow;
  let selectedId;
  let restoreFocus;
  let savedCallback;
  let checkingStorage = false;
  let storageLimitation;

  function close(box) {
    if (session.state.pending) return;
    if (box === dialog) { token.value = ''; form.reset(); savedCallback = null; }
    box.close();
    const row = [...e['connection-rows'].children].find(item => item.dataset.connection === selectedId);
    const replacement = [...(row?.querySelectorAll('button') ?? [])].find(button => button.textContent === restoreFocus?.textContent);
    (restoreFocus?.isConnected ? restoreFocus : replacement || e['add-connection']).focus();
  }
  for (const [box,id] of [[dialog,'cancel-connection'],[grants,'close-git-access'],[remove,'cancel-remove-connection']]) {
    e[id].addEventListener('click', () => close(box));
    box.addEventListener('cancel', event => { event.preventDefault(); close(box); });
  }
  for (const [button, focus] of [['dismiss-connection','add-connection'], ['dismiss-git-access','git-access-url']]) {
    e[button].addEventListener('click', () => {
      if (button === 'dismiss-connection') storageLimitation = undefined;
      session.clearMessage();
      e[focus].focus({preventScroll:true});
    });
  }
  function syncProvider() {
    const cloud = provider.value === 'bitbucket-cloud';
    const github = provider.value === 'github';
    const server = provider.value === 'bitbucket-server';
    e['connection-installation-field'].hidden = cloud;
    e['connection-workspace-field'].hidden = !cloud;
    e['connection-username-field'].hidden = github;
    installation.disabled = cloud;
    username.disabled = github;
    workspace.disabled = !cloud;
    username.type = cloud ? 'email' : 'text';
    e['connection-username-caption'].textContent = cloud ? 'Atlassian account email' : 'Bitbucket username';
    e['connection-token-caption'].textContent = cloud ? 'Atlassian API token' : 'Personal access token';
    for (const [field, hint] of [[installation, 'connection-installation-hint'], [token, 'connection-token-hint']]) {
      e[hint].hidden = !server;
      if (server) field.setAttribute('aria-describedby', hint);
      else field.removeAttribute('aria-describedby');
    }
    installation.value = github ? 'https://github.com' : '';
    installation.placeholder = github ? 'https://github.example.org' : 'https://git.example.org/bitbucket';
    workspace.value = username.value = token.value = '';
  }
  provider.addEventListener('change', () => { session.clearMessage(); syncProvider(); });
  function showStorageLimitation(message) {
    storageLimitation = message;
    renderConnections();
  }
  async function openAdd(trigger, onSaved, showLimitation = showStorageLimitation, isCurrent = () => trigger.isConnected && trigger.getClientRects().length > 0) {
    if (session.state.pending || dialog.open || checkingStorage) return;
    checkingStorage = true;
    const limitation = await checkCredentialStorage();
    checkingStorage = false;
    if (session.state.pending || dialog.open || !isCurrent()) return;
    showLimitation(limitation);
    if (limitation) return;
    session.clearMessage();
    restoreFocus = trigger;
    savedCallback = onSaved;
    form.reset();
    syncProvider();
    dialog.showModal();
    e['connection-name'].focus();
  }
  e['add-connection'].addEventListener('click', event => void openAdd(event.currentTarget));
  form.addEventListener('submit', async event => {
    event.preventDefault();
    const input = connectionInput(provider.value, {name:e['connection-name'].value, installation:installation.value,
      username:username.value, workspace:workspace.value, token:token.value});
    token.value = '';
    const saved = await session.save(input);
    if (saved) {
      const notify = savedCallback;
      close(dialog);
      notify?.(saved.id);
    } else token.focus();
  });
  e['retry-connections'].addEventListener('click', session.load);
  e['git-access-form'].addEventListener('submit', async event => {
    event.preventDefault();
    if (await session.grant(selectedId, e['git-access-url'].value.trim())) e['git-access-url'].value = '';
  });
  e['confirm-remove-connection'].addEventListener('click', async () => {
    if (await session.remove(selectedId)) close(remove);
  });

  function row(data) {
    const item = el('article', '', 'catalog-row connection-row');
    item.setAttribute('role','listitem');
    item.dataset.connection = data.id;
    const info = el('div','','connection-info');
    info.append(el('strong',data.name), el('span',providerNames[data.provider] + ' · ' + data.account, 'subtle'),
      el('code',data.installation + (data.workspace ? ' · ' + data.workspace : ''), 'mono'));
    const tools = el('div','','connection-actions');
    tools.append(action('Verify API', () => session.verify(data.id)),
      action('Git access', event => {
        restoreFocus = event.currentTarget;
        selectedId = data.id;
        session.clearMessage();
        e['git-access-url'].value = '';
        grants.showModal();
        e['git-access-url'].focus();
      }), action('Remove', event => {
        restoreFocus = event.currentTarget;
        selectedId = data.id;
        session.clearMessage();
        e['remove-connection-name'].textContent = data.name;
        remove.showModal();
        e['cancel-remove-connection'].focus();
      }));
    const replace = action('Replace token', event => rotation.open(data, event.currentTarget));
    replace.dataset.replaceToken = '';
    tools.insertBefore(replace, tools.lastChild);
    item.append(info,tools);
    return item;
  }

  function renderConnections() {
    rotation.render();
    const s = session.state;
    const busy = !!s.pending;
    e['connection-inputs'].disabled = busy;
    e['add-connection'].disabled = busy;
    e['connection-submit'].textContent = busy ? 'Verifying…' : 'Verify and save';
    e['git-access-submit'].textContent = s.pending === 'authorize_repository_git' ? 'Verifying…' : 'Verify and grant';
    for (const id of ['connection-submit','cancel-connection','git-access-url','git-access-submit','close-git-access','cancel-remove-connection','confirm-remove-connection']) e[id].disabled = busy;
    const current = s.rows.find(r => r.id === selectedId);
    if (s.rows !== displayedRows) {
      displayedRows = s.rows;
      e['connection-rows'].replaceChildren(...s.rows.map(row));
    }
    if (current !== displayedGrantRow) {
      displayedGrantRow = current;
      e['git-access-name'].textContent = current?.name ?? '';
      e['git-access-empty'].hidden = !!current?.gitRepositories.length;
      e['git-access-list'].replaceChildren(...(current?.gitRepositories ?? []).map(url => {
        const entry = el('li','','grant-row');
        entry.append(el('code',url,'mono'), action('Revoke', () => session.revoke(current.id,url)));
        return entry;
      }));
    }
    for (const container of [e['connection-rows'],e['git-access-list']]) {
      for (const button of container.querySelectorAll('button')) button.disabled = busy;
    }
    e['connection-availability'].hidden = s.rows.length > 0 && !s.listError;
    e['connection-availability'].textContent = s.listError || (s.loading ? 'Reading saved connections…' : 'No saved connections.');
    e['retry-connections'].hidden = !s.listError;
    e['retry-connections'].disabled = busy || s.loading;
    for (const id of ['connection-error','git-access-error','remove-connection-error']) {
      e[id].textContent = s.error;
      e[id].hidden = !s.error;
    }
    const status = storageLimitation || s.error || s.feedback || (s.pending === 'verify_connection' ? 'Verifying API access…' : '');
    e['connection-result'].hidden = !status;
    e['connection-result'].textContent = status;
    e['dismiss-connection'].hidden = !status || busy;
    e['connection-result'].toggleAttribute('data-error', !!(storageLimitation || s.error));
    e['git-access-result'].textContent = s.feedback;
    e['git-access-result'].hidden = !s.feedback;
    e['dismiss-git-access'].hidden = !s.feedback || busy;
  }
  return { renderConnections, openAdd };
}
