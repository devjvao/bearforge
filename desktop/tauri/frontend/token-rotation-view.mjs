export function bindTokenRotationView(elements, session) {
  const dialog = elements['replace-token-dialog'];
  const token = elements['replace-token-value'];
  const error = elements['replace-token-error'];
  let selectedId;
  let opener;

  function close() {
    if (session.state.pending) return;
    token.value = '';
    dialog.close();
    const row = [...elements['connection-rows'].children].find(item => item.dataset.connection === selectedId);
    const replacement = row?.querySelector('[data-replace-token]');
    (opener?.isConnected ? opener : replacement ?? elements['add-connection']).focus();
    selectedId = opener = undefined;
  }

  function open(connection, trigger) {
    if (session.state.pending || dialog.open) return;
    session.clearMessage();
    selectedId = connection.id;
    opener = trigger;
    elements['replace-token-account'].textContent = connection.name + ' · ' + connection.account + ' · ' + connection.installation;
    dialog.showModal();
    token.focus();
  }

  elements['replace-token-cancel'].addEventListener('click', close);
  dialog.addEventListener('cancel', event => {
    event.preventDefault();
    close();
  });
  elements['replace-token-form'].addEventListener('submit', async event => {
    event.preventDefault();
    if (!selectedId || session.state.pending) return;
    const replacement = token.value;
    token.value = '';
    if (await session.replaceToken(selectedId, replacement)) close();
    else token.focus();
  });

  function render() {
    const busy = !!session.state.pending;
    token.disabled = elements['replace-token-cancel'].disabled = elements['replace-token-submit'].disabled = busy;
    elements['replace-token-submit'].textContent = session.state.pending === 'replace_connection_token' ? 'Verifying…' : 'Verify and replace';
    error.textContent = session.state.error;
    error.hidden = !session.state.error;
  }

  return { open, render };
}
