<style>
#wx-bridge {
    --line: rgba(128, 138, 150, .32);
    container-type: inline-size;
    font-variant-numeric: tabular-nums;
    overflow-wrap: anywhere;
}
#wx-bridge .bridge-row { display: flex; flex-wrap: wrap; align-items: center; gap: 8px; }
#wx-bridge .bridge-head { justify-content: space-between; padding: 16px 18px; gap: 12px; }
#wx-bridge h3, #wx-bridge h4 { margin: 0; line-height: 1.4; font-family: inherit; font-weight: 600; }
#wx-bridge h3 { font-size: 19px; }
#wx-bridge h4 { font-size: 16px; margin-bottom: 12px; }
#wx-bridge .bridge-brand { color: #148454; font-size: 24px; }
#wx-bridge .bridge-status {
    display: inline-flex; gap: 7px; align-items: center; border: 1px solid var(--line);
    padding: 4px 10px; border-radius: 16px; font-size: 13px; font-weight: 600;
}
#wx-bridge .bridge-status::before {
    content: ""; width: 9px; height: 9px; border-radius: 50%; background: var(--indicator, #8594a4);
}
#wx-bridge [data-tone="ok"] { --indicator: #15945a; background: rgba(22, 163, 95, .09); }
#wx-bridge [data-tone="warn"] { --indicator: #db8c0b; background: rgba(219, 140, 11, .09); }
#wx-bridge [data-tone="error"] { --indicator: #d64545; background: rgba(214, 69, 69, .09); }
#wx-bridge .nav-tabs { padding-left: 12px; display: flex; flex-wrap: wrap; }
#wx-bridge .nav-tabs > li > a { padding: 10px 14px; }
#wx-bridge .nav-tabs .active > a { font-weight: 600; box-shadow: inset 0 3px #d34b16; }
#wx-bridge .tab-pane { padding: 20px; }
#wx-bridge .bridge-grid { display: grid; grid-template-columns: minmax(0, 3fr) minmax(0, 2fr); gap: 24px; }
#wx-bridge .bridge-side { border-left: 1px solid var(--line); padding-left: 24px; }
#wx-bridge .bridge-fields { display: grid; gap: 14px; min-width: 0; }
#wx-bridge .bridge-fields .form-control { width: 100%; min-width: 0; max-width: none; }
#wx-bridge .bridge-fields label { display: block; margin: 0 0 5px; }
#wx-bridge .bridge-hint { font-size: 13px; line-height: 1.5; margin: 5px 0 0; }
#wx-bridge .bridge-steps { padding-left: 20px; line-height: 1.55; margin-bottom: 16px; }
#wx-bridge .bridge-steps li + li { margin-top: 6px; }
#wx-bridge .bridge-qr { display: grid; grid-template-columns: 248px minmax(0, 1fr); align-items: center; gap: 24px; }
#wx-bridge .bridge-frame {
    aspect-ratio: 1; width: 100%; max-width: 248px; background: #fff; color: #485361;
    border: 1px solid #cbd1d7; border-radius: 6px; display: grid; place-items: center;
    padding: 8px; margin: auto; text-align: center;
}
#wx-bridge .bridge-frame img { display: block; width: 100%; height: auto; }
#wx-bridge .bridge-frame i { display: block; font-size: 52px; margin-bottom: 14px; }
#wx-bridge .bridge-meta {
    display: grid; grid-template-columns: repeat(auto-fit, minmax(min(130px, 100%), 1fr)); gap: 14px;
    border-top: 1px solid var(--line); padding: 14px 0 0; margin: 20px 0 0;
}
#wx-bridge .bridge-meta dt { font-size: 13px; font-weight: 400; margin-bottom: 3px; }
#wx-bridge .bridge-meta dd { font-size: 15px; font-weight: 600; margin: 0; }
#wx-bridge .bridge-list { display: grid; grid-template-columns: auto minmax(0, 1fr); gap: 9px 14px; }
#wx-bridge .bridge-list dd { margin: 0; }
#wx-bridge .bridge-rule { border-top: 1px solid var(--line); padding-top: 16px; margin-top: 16px; }
#wx-bridge .bridge-tool { border: 1px solid var(--line); border-radius: 5px; padding: 12px 16px; min-width: 0; }
#wx-bridge .bridge-tool summary { cursor: pointer; font-weight: 600; }
#wx-bridge .bridge-tool[open] > summary { margin-bottom: 12px; }
#wx-bridge .bridge-results:not(:empty) { margin: 10px 0; }
#wx-bridge .bridge-result { padding: 8px 0; border-bottom: 1px solid var(--line); overflow-wrap: anywhere; }
#wx-bridge .bridge-result p { margin: 0; white-space: pre-wrap; }
#wx-bridge .bridge-result .bridge-row { margin-top: 6px; }
#wx-bridge .bridge-side .bridge-hint { margin-bottom: 12px; }
#wx-bridge .bridge-log {
    margin: 14px 0 0; max-height: 55vh; overflow: auto; white-space: pre-wrap;
    background: #18212c; color: #f0f4f8; border: 0; padding: 14px; font-size: 13px;
}
#wx-bridge .alert {
    background: rgba(90, 140, 190, .10); color: inherit; padding: 10px 14px;
    border: 1px solid var(--line); border-left: 4px solid #4988c6;
}
#wx-bridge .alert-success { background: rgba(22, 163, 95, .09); border-left-color: #15945a; }
#wx-bridge .alert-warning { background: rgba(219, 140, 11, .10); border-left-color: #db8c0b; }
#wx-bridge .alert-danger { background: rgba(214, 69, 69, .10); border-left-color: #d64545; }
#wx-bridge .bridge-feedback { margin: 14px 18px 0; }
#wx-bridge .bridge-feedback:empty { display: none; }
#wx-bridge .btn { white-space: normal; min-height: 32px; }
#wx-bridge :focus-visible { outline: 2px solid currentColor; outline-offset: 2px; }
#wx-bridge .bootstrap-select, #wx-bridge .form-control { max-width: 100%; }
#wx-bridge .bridge-token { font-family: monospace; }
#wx-bridge .bridge-group { display: flex; gap: 6px; align-items: center; }
#wx-bridge .bridge-group .form-control { flex: 1; min-width: 0; }
#wx-bridge .bridge-group .btn { flex: none; }
@container (max-width: 670px) {
    #wx-bridge .bridge-grid, #wx-bridge .bridge-qr { grid-template-columns: minmax(0, 1fr); gap: 16px; }
    #wx-bridge .bridge-side { border: 0; padding: 16px 0 0; border-top: 1px solid var(--line); }
    #wx-bridge .tab-pane, #wx-bridge .bridge-head { padding: 14px; }
    #wx-bridge .nav-tabs { padding-left: 4px; }
    #wx-bridge .nav-tabs > li > a { padding: 10px 7px; font-size: 13px; }
    #wx-bridge #frm_general_settings tr, #wx-bridge #frm_general_settings td { display: block; white-space: normal; }
    #wx-bridge #frm_general_settings td + td { border: 0; }
    #wx-bridge #frm_general_settings colgroup { display: none; }
    #wx-bridge #frm_general_settings .form-control { width: 100%; }
}
</style>

<script>
$(function () {
    const api = '/api/wechatbridge/service/';
    const $root = $('#wx-bridge');
    const $tabs = $root.find('[role="tab"]');
    const $token = $('#wx-token');
    let settings = null;
    let status = null;
    let statusRequest = 0, checking = false;
    let tokenRequest = 0;
    let logRequest = 0, loadingLogs = false;
    let online = false;
    let addingIdentity = false;

    function decode(value) {
        return htmlDecode(String(value ?? ''));
    }

    // HTML-escape an identifier for interpolation (ids never ride HTML
    // attributes — actions carry an index into the cached status instead).
    function escId(value) {
        return $('<div>').text(String(value ?? '')).html();
    }

    function feedback(text, level = 'info') {
        const $msg = $('#wx-action-msg');
        $msg.attr('class', 'bridge-feedback alert alert-' + level).text(text);
        clearTimeout(feedback.timer);
        if ($msg[0].getBoundingClientRect().bottom < 0) $msg[0].scrollIntoView({block: 'center'});
        if (level === 'success' || level === 'info') {
            feedback.timer = setTimeout(() => $msg.empty(), 6500);
        }
    }

    function post(button, action, payload, done, settled) {
        const $button = $(button);
        if ($button.prop('disabled')) return;
        $('#wx-action-msg').empty();
        $button.prop('disabled', true).attr('aria-busy', 'true');
        ajaxCall(api + action, payload, function (data, result) {
            $button.prop('disabled', false).removeAttr('aria-busy');
            settled?.();
            if (result !== 'success' || !data || data.ok !== true) {
                feedback(decode(data?.error) || 'Request failed. Check the service and try again.', 'danger');
                return;
            }
            done(data);
        });
    }

    function age(seconds) {
        if (seconds == null) return '—';
        const n = Math.max(0, Math.floor(seconds));
        if (n < 60) return n + 's';
        if (n < 3600) return Math.floor(n / 60) + 'm';
        if (n < 86400) return Math.floor(n / 3600) + 'h ' + Math.floor(n % 3600 / 60) + 'm';
        return Math.floor(n / 86400) + 'd ' + Math.floor(n % 86400 / 3600) + 'h';
    }

    function badge(text, tone) {
        const $badge = $('#wx-status');
        if ($badge.text() !== text) $badge.attr('data-tone', tone || '').text(text);
    }

    function showTab(name, field) {
        $('#tab-' + name + '-link').tab('show').focus();
        if (field) document.getElementById('general.' + field)?.focus();
    }

    $tabs.on('shown.bs.tab', function () {
        $tabs.attr({'aria-selected': 'false', tabindex: '-1'});
        $(this).attr({'aria-selected': 'true', tabindex: '0'});
        $('#wx-action-msg').empty();
        hideToken();
        if (this.id === 'tab-logs-link') loadLogs();
        if (this.id === 'tab-overview-link') loadStatus();
    }).on('keydown', function (e) {
        const index = $tabs.index(this);
        const positions = {ArrowRight: (index + 1) % $tabs.length, ArrowLeft: (index + $tabs.length - 1) % $tabs.length,
                           Home: 0, End: $tabs.length - 1};
        if (positions[e.key] !== undefined) {
            e.preventDefault();
            $tabs.eq(positions[e.key]).tab('show').focus();
        }
    });
    $root.on('click', '[data-setting]', function () {
        showTab('settings', this.dataset.setting);
    });
    $('#btn-wx-view-logs').click(() => showTab('logs'));

    function loadStatus() {
        checking = true;
        const request = ++statusRequest;
        ajaxGet(api + 'status', {}, function (data, result) {
            if (request !== statusRequest) return;
            checking = false;
            status = result === 'success' && data?.ok === true ? data : {};
            renderStatus();
        });
    }

    function renderStatus() {
        if (!status) return;
        const data = status;
        const disabled = settings?.enabled === '0';
        // A failed ctl request cannot distinguish a stopped daemon from a connection error.
        online = !!data.ok;
        const issue = decode(data.last_error);
        const expired = /session expired/i.test(issue);
        const linked = !!data.logged_in && !expired;
        const pollAge = data.last_poll_at ? Math.max(0, Date.now() / 1000 - data.last_poll_at) : null;
        if (online) {
            if (expired) badge('Session expired', 'error');
            else if (!linked) badge(loginId ? 'Waiting for login' : 'Ready to link', 'warn');
            else if (!data.poll_running) badge('Polling paused', 'warn');
            else if (pollAge == null) badge('Awaiting first poll', 'warn');
            else if (pollAge > 120) badge('No recent polls', pollAge > 1800 ? 'error' : 'warn');
            else badge('Connected', 'ok');
        }
        $('#wx-account').text(decode(data.account_id) || '—');
        // §Phase 7: one row per linked identity (default marked; switch or
        // unlink from here). Ids come from the cached status object, never
        // from HTML attributes.
        const accounts = Array.isArray(data.accounts) ? data.accounts : [];
        updateToolIdentity(decode(data.account_id));
        renderAppAccounts(accounts);
        $('#wx-accounts-section').toggle(online && accounts.length > 0);
        $('#wx-accounts').html(accounts.map((a, i) => {
            const state = a.poll_running ? 'Active' : 'Idle';
            const mark = a.default
                ? ' <span class="label label-success" style="margin-left:4px">default</span>'
                : '';
            const actions = [];
            if (!a.default) {
                actions.push('<button type="button" class="btn btn-xs btn-default" data-wx-act="default" data-wx-idx="' + i + '">Make default</button>');
            }
            actions.push('<button type="button" class="btn btn-xs btn-default" data-wx-act="remove" data-wx-idx="' + i + '">Unlink</button>');
            return '<div class="bridge-account-row" style="display:flex;align-items:center;gap:6px;padding:3px 0">'
                + '<span style="flex:1 1 auto;overflow-wrap:anywhere">' + escId(a.account_id) + mark + '</span>'
                + '<span class="bridge-hint">' + state + '</span>'
                + actions.join(' ')
                + '</div>';
        }).join(''));
        $('#wx-user').text(decode(data.user_id) || '—');
        $('#wx-lastpoll').text(pollAge == null ? '—' : age(pollAge) + ' ago');
        $('#wx-poll-state').text(data.poll_running ? 'Active' : 'Idle');
        $('#wx-contacts').text(data.contacts ?? '—');
        $('#wx-pending').text(data.pending_total ?? '—');
        $('#wx-session-age').text(age(data.session_age_s));
        if (linked && !addingIdentity && (loginId || generating)) resetQr();
        $('#btn-wx-logout').toggle(online && linked);
        $('#wx-offline').toggle(!online);
        $('#wx-service-details').toggle(online);
        $('#wx-pair-section').toggle(online && (!linked || addingIdentity));
        $('#wx-cancel-add').toggle(linked && addingIdentity);
        $('#wx-send-section').toggle(online && linked);
        $('#btn-wx-start').toggle(!online && !disabled);
        $('#btn-wx-stop, #btn-wx-restart').toggle(online);
        $('#wx-version').text(data.version ? 'v' + decode(data.version) : '—');
        $('#wx-port').text(data.listen_port || settings?.listen_port || '9511');
        $('#wx-uptime').text(age(data.uptime_s));
        const $issue = $('#wx-issue');
        if ($issue.text() !== issue) $issue.text(issue);
        $issue.toggle(!!issue);
        if (!online) {
            badge(disabled ? 'Disabled' : 'Unavailable', disabled ? '' : 'warn');
            $('#wx-offline-title').text(disabled ? 'Enable WeChat Bridge'
                : 'Cannot reach the service');
            $('#wx-offline-help').text(disabled ? 'Open Settings, enable the bridge and choose Save & Apply. Return here to link your phone.'
                : 'Check the service settings and logs. Refresh the status after starting the service.');
        }
        const webhook = !!settings?.webhook_url;
        $('#wx-hook-state').text(webhook ? 'Configured' : 'No webhook configured');
        $('#btn-wx-webhook-test').toggle(webhook && online);
        $('#wx-hook-help').text(!webhook ? 'Add a webhook URL in Settings to receive bridge events.'
            : online ? 'Send a sample event, then check your receiver.' : 'Start the service to send a test event.');
    }

    $('#btn-wx-refresh').click(loadStatus);
    $root.find('[data-service]').click(function () {
        const action = this.dataset.service;
        if (action === 'stop' && !confirm('Stop WeChat Bridge? Messaging and API access will pause until you start it again.')) return;
        post(this, action, {}, function () {
            feedback('Service ' + action + ' requested. Checking status…');
            setTimeout(loadStatus, 850);
        });
    });
    $('#btn-wx-logout').click(function () {
        if (!confirm('Unlink WeChat from this firewall? This clears the saved session. You will need to link again.')) return;
        post(this, 'logout', {}, function () {
            $('#wx-message-form')[0].reset();
            $('#wx-queue-form')[0].reset();
            $('#wx-send-mode').trigger('change');
            feedback('Account unlinked.', 'success');
            loadStatus();
        });
    });

    // §Phase 7: per-identity actions from the Identities list.
    $('#wx-accounts').on('click', '[data-wx-act]', function () {
        const act = this.dataset.wxAct;
        const acct = (status?.accounts || [])[Number(this.dataset.wxIdx)];
        if (!acct || !acct.account_id) return;
        if (act === 'default') {
            if (!confirm('Make ' + acct.account_id + ' the default identity? Unscoped API requests will target it.')) return;
            post(this, 'accountdefault', {account_id: acct.account_id}, function () {
                feedback('Default identity switched.', 'success');
                loadStatus();
            });
        } else if (act === 'remove') {
            if (!confirm('Unlink identity ' + acct.account_id + '? Its session is cleared; linked apps using it stop until you link again.')) return;
            post(this, 'accountremove', {account_id: acct.account_id}, function () {
                feedback('Identity removed.', 'success');
                loadStatus();
            });
        }
    });

    // Each login has its own polling chain. A late response must never replace a newer QR.
    let loginId = '', qrUrl = '', qrDeadline = 0, generation = 0, generating = false;
    const $verify = $('#wx-verify-code');

    function resetQr(message = '') {
        generation++;
        generating = false;
        loginId = qrUrl = '';
        qrDeadline = 0;
        $('#btn-wx-verify').prop('disabled', false);
        $('#wx-qr-img').hide().removeAttr('src');
        $('#wx-qr-idle').show();
        $('#wx-verify-panel, #btn-wx-copy-qr-url').hide();
        $('#btn-wx-qr').prop('disabled', false).removeClass('btn-default').addClass('btn-primary').text('Generate QR code');
        $('#wx-qr-exp').empty();
        $('#wx-qr-state').text(message);
        if (message && online) badge('Ready to link', 'warn');
        $verify.val('');
    }

    function countdown() {
        if (!qrDeadline) return;
        const remaining = Math.ceil((qrDeadline - Date.now()) / 1000);
        if (remaining <= 0) resetQr('Login expired. Generate a new QR code.');
        else $('#wx-qr-exp').text('Login expires in ' + age(remaining));
    }
    setInterval(countdown, 1000);

    function pollQr(gen) {
        if (gen !== generation || !loginId) return;
        ajaxGet(api + 'qrstatus', {login_id: loginId}, (data, result) => handleQr(gen, data, result));
    }

    function handleQr(gen, data, result, verifying = false) {
        if (gen !== generation) return;
        const firstPoll = generating;
        generating = false;
        $('#btn-wx-qr, #btn-wx-verify').prop('disabled', false);
        if (result !== 'success' || !data?.ok) {
            const error = decode(data?.error);
            if (!loginId || /expired login_id|cancel+ed/i.test(error)) {
                resetQr(error || 'Could not start login. Try again.');
            } else if (verifying) {
                $('#wx-qr-state').text(error || 'Verification failed. Check the code and retry.');
                if ($('#wx-tab-overview').hasClass('active')) $verify.focus().select();
            } else {
                $('#wx-qr-state').text('Could not check login. Retrying…');
                setTimeout(() => pollQr(gen), 3000);
            }
            return;
        }
        $('#wx-verify-panel').hide();
        $verify.val('');
        if (data.status === 'confirmed') {
            addingIdentity = false;
            resetQr();
            feedback('WeChat account linked.', 'success');
            loadStatus();
            return;
        }
        if (data.qrcode_svg_b64) {
            loginId = decode(data.login_id || loginId);
            qrUrl = decode(data.qrcode_url);
            if (!loginId) return resetQr('Missing login details. Generate a new QR code.');
            // A rotated image still belongs to the original login window.
            if (!qrDeadline) qrDeadline = Date.now() + (data.expires_in || 300) * 1000;
            $('#wx-qr-img').attr('src', 'data:image/svg+xml;base64,' + data.qrcode_svg_b64).show();
            $('#wx-qr-idle').hide();
            $('#btn-wx-copy-qr-url').toggle(!!qrUrl);
            $('#btn-wx-qr').removeClass('btn-primary').addClass('btn-default').text('New QR code');
            $('#wx-qr-state').text(decode(data.message) || 'Waiting for you to scan the code.');
            badge('Waiting for login', 'warn');
            countdown();
        } else if (!loginId || data.status === 'expired') {
            resetQr('Login ended. Generate a new QR code.');
            return;
        } else if (data.status === 'need_verifycode') {
            $('#wx-qr-state').text('Enter the verification code shown on your phone.');
            $('#wx-verify-panel').show();
            if ($('#wx-tab-overview').hasClass('active')) $verify.focus();
            return;
        } else {
            $('#wx-qr-state').text(data.status === 'scanned' ? 'Scanned. Confirm login on your phone.' : 'Waiting for you to scan the code.');
        }
        if (firstPoll) pollQr(gen);
        else setTimeout(() => pollQr(gen), 2000);
    }

    $('#wx-add-identity').click(function () {
        addingIdentity = true;
        renderStatus();
        $('#wx-pair-section')[0].scrollIntoView({block: 'start'});
        $('#btn-wx-qr').focus();
    });
    $('#wx-cancel-add').click(function () {
        addingIdentity = false;
        resetQr();
        renderStatus();
        $('#wx-add-identity').focus();
    });
    $('#btn-wx-qr').click(function () {
        $('#wx-action-msg').empty();
        resetQr('Requesting a QR code from WeChat…');
        generating = true;
        const gen = generation;
        $(this).prop('disabled', true);
        ajaxCall(api + 'qr', {}, (data, result) => handleQr(gen, data, result));
    });
    $('#btn-wx-copy-qr-url').click(() => copyText(qrUrl, 'QR link'));
    $('#wx-verify-panel').submit(function (e) {
        e.preventDefault();
        const code = $verify.val().trim();
        if (!loginId || $('#btn-wx-verify').prop('disabled')) return;
        if (!code) {
            $('#wx-qr-state').text('Enter the code shown on your phone.');
            $verify.focus();
            return;
        }
        const gen = generation;
        $('#btn-wx-verify').prop('disabled', true);
        ajaxCall(api + 'qrverify', {login_id: loginId, code}, (data, result) => handleQr(gen, data, result, true));
    });

    // Keep saved values separate from edits that have not been applied yet.
    function readSettings() {
        const {enabled, listen_address, listen_port, webhook_url, notify_target} = getFormData('frm_general_settings').general;
        settings = {enabled, listen_address, listen_port, webhook_url, notify_target};
        const address = settings.listen_address || '';
        const host = ['0.0.0.0', '::', ''].includes(address) ? window.location.hostname : address;
        const displayHost = host.includes(':') && !host.startsWith('[') ? '[' + host + ']' : host;
        $('#wx-api-url').text('http://' + (displayHost || 'router') + ':' + settings.listen_port + '/api/v1');
        $('#wx-notify-target').text(settings.notify_target || 'filehelper');
        renderStatus();
    }

    mapDataToFormUI({frm_general_settings: '/api/wechatbridge/general/get'}).done(function (data) {
        if (!data?.frm_general_settings?.general) {
            $('#wx-tab-settings-error').show();
            return;
        }
        formatTokenizersUI();
        $('#frm_general_settings .selectpicker').selectpicker('refresh');
        readSettings();
        $('#btn-wx-save').prop('disabled', false);
        $('#frm_general_settings').on('input change', () => $('#wx-save-result').text('Unsaved changes'));
    });

    $('#btn-wx-save').click(function () {
        const $save = $(this).prop('disabled', true);
        const $form = $('#frm_general_settings');
        const $result = $('#wx-save-result');
        $result.text('Saving…');
        $form.prop('inert', true);
        function finish(text) {
            $form.prop('inert', false);
            $save.prop('disabled', false);
            $result.text(text);
        }
        function failed(data) {
            finish(decode(data?.error) || 'Could not save. Check the highlighted fields and try again.');
            const first = Object.keys(data?.validations || {})[0];
            const field = document.getElementById(first);
            if (field) {
                field.scrollIntoView({block: 'center'});
                field.focus();
            }
        }
        saveFormToEndpoint('/api/wechatbridge/general/set', 'frm_general_settings', function (data) {
            if (data?.result !== 'saved') return failed(data);
            readSettings();
            ajaxCall(api + 'reconfigure', {}, function (reply, result) {
                if (result !== 'success' || reply?.ok !== true) {
                    finish('Settings saved, but could not apply them. Check Logs and try again.');
                } else {
                    finish('Settings saved. Check service status on Overview.');
                    if (settings.enabled === '1' && !online && $('#wx-tab-settings').hasClass('active')) {
                        showTab('overview');
                        feedback('Settings saved. The service may take a few seconds to start.', 'success');
                        return;
                    }
                }
                loadStatus();
            });
        }, true, failed);
    });

    async function copyText(value, label) {
        if (!value) return;
        try {
            await navigator.clipboard.writeText(value);
            feedback(label + ' copied.', 'success');
        } catch (_) {
            feedback(label === 'API token' ? 'Clipboard unavailable. Choose Show, then select and copy the token.'
                : 'Clipboard unavailable. Select the text and copy it manually.', 'warning');
        }
    }

    function hideToken() {
        tokenRequest++;
        $token.val('').attr('type', 'password');
        $('#btn-wx-token').text('Show');
    }
    $('#btn-wx-token, #btn-wx-copy-token').click(function () {
        const reveal = this.id === 'btn-wx-token';
        if ($token.val()) return reveal ? hideToken() : copyText($token.val(), 'API token');
        const request = ++tokenRequest;
        ajaxGet(api + 'token', {}, function (data, result) {
            if (request !== tokenRequest) return;
            if (result !== 'success' || !data?.ok || !data.token) {
                feedback('Token unavailable. Start the bridge once, then try again.', 'warning');
                return;
            }
            const token = decode(data.token);
            if (!reveal) return copyText(token, 'API token');
            $token.attr('type', 'text').val(token);
            $('#btn-wx-token').text('Hide');
        });
    });
    $(document).on('visibilitychange', function () {
        if (document.hidden) hideToken();
        else loadStatus();
    });
    $('#btn-wx-webhook-test').click(function () {
        post(this, 'webhookTest', {}, function (data) {
            if (data.webhook_configured === false) feedback('No webhook configured. Check Settings.', 'warning');
            else feedback('Test event queued. Check your webhook receiver for delivery.', 'success');
        });
    });

    $('#wx-send-mode').change(function () {
        $('#wx-action-msg').empty();
        const notify = this.value === 'notify';
        $('#wx-recipient').toggle(!notify);
        $('#wx-send-to').prop('required', !notify);
        $('#wx-notify-hint').toggle(notify);
        $('#btn-wx-send').text(notify ? 'Send notification' : 'Send message');
    });

    function validRecipient(input) {
        if (/^[A-Za-z0-9_@.:\-]{1,128}$/.test(input.val().trim())) return true;
        feedback('Use a user ID or remark up to 128 characters. Use letters, digits or _ @ . : - without spaces.', 'warning');
        input.focus();
        return false;
    }

    $('#wx-message-form').submit(function (e) {
        e.preventDefault();
        const notify = $('#wx-send-mode').val() === 'notify';
        const $to = $('#wx-send-to');
        const $text = $('#wx-send-text');
        const text = $text.val();
        if (!notify && !validRecipient($to)) return;
        if (!text.trim()) return feedback('Enter a message.', 'warning');
        if (notify && !settings) return feedback('Could not load the notification recipient. Reload settings first.', 'warning');
        const to = notify ? $('#wx-notify-target').text() : $to.val().trim();
        post('#btn-wx-send', notify ? 'notify' : 'sendText', notify ? {text} : {to, text}, function (data) {
            if ($text.val() === text) $text.val('');
            $('#wx-check-queued').toggle(!!data.entry_id).attr('data-delivery', data.entry_id || '');
            if (data.buffered || data.delivery_stage === 'buffered') {
                feedback('Queued for ' + to + '. Delivery is pending.', 'warning');
            } else if (data.delivery_stage === 'accepted_unconfirmed') {
                feedback('WeChat accepted the message for ' + to + '. Delivery is unconfirmed.', 'warning');
            } else {
                feedback('Message sent to ' + to + '.', 'success');
            }
            loadStatus();
        });
    });
    $('#wx-queue-form').submit(function (e) {
        e.preventDefault();
        const $to = $('#wx-pull-to');
        if (!validRecipient($to)) return;
        post('#btn-wx-pull', 'pull', {to: $to.val().trim()}, function (data) {
            const count = data.flushed?.length ?? 0;
            const reason = data.stopped_reason;
            const messages = {
                quota_10: 'Wait for the contact to reply before retrying.',
                uncertain: 'Delivery is unconfirmed. Check before retrying.',
                failed: 'Delivery failed. Check the service logs.',
                api_limit: 'WeChat limited delivery. Try again later.',
                budget: 'More messages may still be queued.'
            };
            const pause = messages[reason];
            feedback('Messages released from the queue: ' + count + '.' + (pause ? ' ' + pause : ''), pause ? 'warning' : 'success');
            loadStatus();
        });
    });

    function runTool(button, operation, payload, done) {
        post(button, 'tools', {operation, payload: JSON.stringify(payload)}, done);
    }

    function renderResults(id, items, render, emptyText) {
        const $list = $(id).empty();
        if (!items.length) $list.text(emptyText);
        for (const item of items) render(item, $('<div class="bridge-result">').appendTo($list));
    }

    function resultButton($row, label, handler) {
        $('<button type="button" class="btn btn-default btn-sm">').text(label).on('click', handler).appendTo($row);
    }

    $('#wx-contacts-load').click(function () {
        const identity = toolIdentity;
        runTool(this, 'contacts', {account_id: identity}, data => {
            if (identity !== toolIdentity) return;
            renderResults('#wx-contacts-list', data.contacts || [], (contact, $row) => {
                const id = decode(contact.user_id);
                $('<strong>').text(decode(contact.remark || contact.name) || id).appendTo($row);
                $('<p>').text(id + ' · ' + (contact.can_proactive ? 'Can receive messages' : 'Delivery may wait for a reply')).appendTo($row);
                resultButton($row, 'Message', () => {
                    $('#wx-send-mode').val('text').trigger('change');
                    $('#wx-send-to').val(id);
                    showTab('overview');
                    $('#wx-send-text').focus();
                });
            }, 'No contacts yet. Ask a contact to message the linked bot first.');
        });
    });

    let historyCursor = null;
    let toolIdentity = '';
    function updateToolIdentity(id) {
        if (id === toolIdentity) return;
        toolIdentity = id;
        historyCursor = null;
        $('#wx-history-list, #wx-contacts-list, #wx-delivery-result').empty();
        $('#wx-history-older, #wx-check-queued').hide();
    }
    $('#wx-history-load, #wx-history-older').click(function () {
        const older = this.id === 'wx-history-older';
        if (older && historyCursor === null) return;
        const other = older ? '#wx-history-load' : '#wx-history-older';
        $(other).prop('disabled', true);
        const finish = () => $(other).prop('disabled', false);
        const operation = 'messages';
        const identity = toolIdentity;
        const payload = JSON.stringify({account_id: identity, before_seq: older ? historyCursor : null});
        post(this, 'tools', {operation, payload}, data => {
            if (identity !== toolIdentity) return;
            const messages = data.messages || [];
            renderResults('#wx-history-list', messages, (message, $row) => {
                $('<strong>').text(decode(message.from_name || message.from) || 'Unknown sender').appendTo($row);
                $('<p class="bridge-hint">').text(new Date(Number(message.ts) * 1000).toLocaleString() + ' · ' +
                    decode(message.msg_type)).appendTo($row);
                $('<p>').text(decode(message.text)).appendTo($row);
            }, 'No messages on this page.');
            historyCursor = data.has_more && messages.length ? messages[messages.length - 1].seq : null;
            $('#wx-history-older').toggle(historyCursor !== null);
        }, finish);
    });

    $('#wx-delivery-form').submit(function (event) {
        event.preventDefault();
        const id = $('#wx-delivery-id').val().trim();
        if (!id) return;
        $('#wx-delivery-result').empty();
        const identity = toolIdentity;
        runTool('#wx-delivery-load', 'delivery', {id, account_id: identity}, data => {
            if (identity !== toolIdentity) return;
            const labels = {direct: 'Sent directly', confirmed: 'Confirmed', accepted_unconfirmed: 'Accepted. Delivery unconfirmed.',
                buffered: 'Queued. Waiting for delivery.', pulled: 'Released from the queue', uncertain: 'Delivery uncertain',
                discarded: 'Discarded', failed: 'Failed'};
            $('#wx-delivery-result').text(labels[data.delivery_stage] || decode(data.delivery_stage));
        });
    });
    $('#wx-check-queued').click(function () {
        $('#wx-delivery-id').val(this.dataset.delivery);
        showTab('tools');
        $('#wx-delivery-form').closest('details').prop('open', true);
        $('#wx-delivery-load').click();
    });

    let appTokenRequest = 0;
    function clearAppToken() {
        appTokenRequest++;
        $('#wx-mcp-token').val('').hide();
        $('#wx-app-secret').hide();
        $('#wx-app-token').val('').attr('type', 'password');
        $('#wx-app-hide').text('Show token');
    }
    $tabs.on('shown.bs.tab', clearAppToken);
    $(document).on('visibilitychange', () => { if (document.hidden) clearAppToken(); });
    function renderAppAccounts(accounts) {
        const $select = $('#wx-app-account');
        const ids = JSON.stringify(accounts.map(({account_id, default: primary}) => [account_id, primary]));
        if ($select.data('account-ids') === ids) return;
        $select.data('account-ids', ids);
        const previous = $select.val();
        $select.empty();
        for (const account of accounts) {
            const id = decode(account.account_id);
            $('<option>').val(id).text(id).prop('selected', account.default === true).appendTo($select);
        }
        $('<option value="*">').text('All linked accounts').appendTo($select);
        if (previous && accounts.some(account => decode(account.account_id) === previous)) $select.val(previous);
        if (!$('#wx-app-create').is('[aria-busy]')) $('#wx-app-create').prop('disabled', accounts.length === 0);
    }
    $('#wx-apps-load').click(function () {
        runTool(this, 'apps', {}, data => renderResults('#wx-apps-list', data.apps || [], (app, $row) => {
            const name = decode(app.name);
            $('<strong>').text(name).appendTo($row);
            $('<p>').text(decode(app.account) || 'All linked accounts').appendTo($row);
            resultButton($row, 'Revoke', function () {
                if (!confirm('Revoke the token for “' + name + '”? This app will lose access.')) return;
                runTool(this, 'app-revoke', {name}, () => $('#wx-apps-load').click());
            });
        }, 'No iLink apps registered.'));
    });
    $('#wx-app-form').submit(function (event) {
        event.preventDefault();
        clearAppToken();
        const request = appTokenRequest;
        const name = $('#wx-app-name').val().trim();
        const account = $('#wx-app-account').val();
        if (!account || (account === '*' && !confirm('Allow this iLink app to use every linked account?'))) return;
        runTool('#wx-app-create', 'app-create', {name, account: account === '*' ? null : account}, data => {
            if (request === appTokenRequest && !document.hidden && $('#wx-tools').hasClass('active')) {
                $('#wx-app-token').val(decode(data.token));
                $('#wx-app-secret').show();
            }
            $('#wx-apps-load').click();
        });
    });
    $('#wx-app-copy').click(() => copyText($('#wx-app-token').val(), 'iLink token'));
    $('#wx-app-hide').click(function () {
        const $token = $('#wx-app-token');
        const show = $token.attr('type') === 'password';
        $token.attr('type', show ? 'text' : 'password');
        $(this).text(show ? 'Hide token' : 'Show token');
    });
    $('#wx-mcp-copy').click(function () {
        const request = appTokenRequest;
        runTool(this, 'mcp-token', {}, data => {
            if (request !== appTokenRequest || document.hidden) return;
            const $token = $('#wx-mcp-token').val(decode(data.token)).hide();
            navigator.clipboard?.writeText($token.val()).then(() => {
                if (request !== appTokenRequest) return;
                $token.val('');
                feedback('MCP token copied.', 'success');
            }).catch(() => {
                if (request !== appTokenRequest) return;
                $token.show().focus().select();
                feedback('Clipboard unavailable. Copy the selected token.', 'warning');
            });
            if (!navigator.clipboard) $token.show().focus().select();
        });
    });
    $('#wx-realname-start').click(function () {
        $('#wx-realname-link').hide().removeAttr('href');
        $('#wx-realname-check').hide();
        $('#wx-realname-result').empty();
        runTool(this, 'verify-start', {}, data => {
            let url;
            try {
                url = new URL(decode(data.auth_url));
            } catch (_) {
                return feedback('WeChat did not return a verification link.', 'danger');
            }
            if (url.protocol !== 'https:') return feedback('WeChat did not return an HTTPS verification link.', 'danger');
            $('#wx-realname-link').attr('href', url.href).show();
            $('#wx-realname-check').show();
            $('#wx-realname-result').text('Open the WeChat link and complete verification, then check the result here.');
        });
    });
    $('#wx-realname-check').click(function () {
        runTool(this, 'verify-status', {}, data => {
            $('#wx-realname-result').text(data.auth_status === 'passed'
                ? 'Verification passed. Generate a new QR code to link WeChat.'
                : 'WeChat verification status: ' + decode(data.auth_status));
        });
    });

    function loadLogs() {
        loadingLogs = true;
        const request = ++logRequest;
        const $output = $('#wx-log-output');
        const lines = $('#wx-log-lines').val();
        ajaxGet(api + 'logs?lines=' + encodeURIComponent(lines), {}, function (data, result) {
            if (request !== logRequest) return;
            loadingLogs = false;
            const ok = result === 'success' && data?.ok;
            const text = ok ? decode(data.lines) : '';
            $output.text(ok ? text || 'No log entries yet.' : 'Could not load logs. Try Refresh.');
            $('#btn-wx-logs-copy').prop('disabled', !text);
        });
    }
    $('#btn-wx-logs-refresh').click(loadLogs);
    $('#wx-log-lines').change(loadLogs);
    $('#btn-wx-logs-copy').click(() => copyText($('#wx-log-output').text(), 'Logs'));
    setInterval(function () {
        if (!document.hidden && !loadingLogs && $('#wx-tab-logs').hasClass('active') && $('#wx-logs-auto').is(':checked')) loadLogs();
    }, 5000);
    loadStatus();
    setInterval(function () { if (!document.hidden && !checking) loadStatus(); }, 3000);
});
</script>

<div class="content-box" id="wx-bridge">
    <div class="bridge-row bridge-head">
        <div class="bridge-row">
            <i class="fab fa-weixin bridge-brand" aria-hidden="true"></i>
            <h3>{{ lang._('WeChat Bridge') }}</h3>
            <span id="wx-status" class="bridge-status" role="status">{{ lang._('Checking…') }}</span>
        </div>
        <div class="bridge-row">
            <button id="btn-wx-start" class="btn btn-primary btn-sm" data-service="start" style="display:none"><i class="fa fa-play" aria-hidden="true"></i> {{ lang._('Start') }}</button>
            <button id="btn-wx-restart" class="btn btn-default btn-sm" data-service="restart" style="display:none"><i class="fa fa-undo" aria-hidden="true"></i> {{ lang._('Restart') }}</button>
            <button id="btn-wx-stop" class="btn btn-default btn-sm" data-service="stop" style="display:none"><i class="fa fa-stop" aria-hidden="true"></i> {{ lang._('Stop') }}</button>
            <button id="btn-wx-refresh" class="btn btn-default btn-sm"><i class="fa fa-sync" aria-hidden="true"></i> {{ lang._('Refresh') }}</button>
        </div>
    </div>
    <ul class="nav nav-tabs" role="tablist" aria-label="{{ lang._('WeChat Bridge') }}">
        <li role="presentation" class="active"><a id="tab-overview-link" href="#wx-tab-overview" data-toggle="tab" role="tab" aria-controls="wx-tab-overview" aria-selected="true">{{ lang._('Overview') }}</a></li>
        <li role="presentation"><a id="tab-settings-link" href="#wx-tab-settings" data-toggle="tab" role="tab" aria-controls="wx-tab-settings" aria-selected="false" tabindex="-1">{{ lang._('Settings') }}</a></li>
        <li role="presentation"><a id="tab-api-link" href="#wx-api" data-toggle="tab" role="tab" aria-controls="wx-api" aria-selected="false" tabindex="-1">{{ lang._('API & webhooks') }}</a></li>
        <li role="presentation"><a id="tab-tools-link" href="#wx-tools" data-toggle="tab" role="tab" aria-controls="wx-tools" aria-selected="false" tabindex="-1">{{ lang._('Tools') }}</a></li>
        <li role="presentation"><a id="tab-logs-link" href="#wx-tab-logs" data-toggle="tab" role="tab" aria-controls="wx-tab-logs" aria-selected="false" tabindex="-1">{{ lang._('Logs') }}</a></li>
    </ul>
    <div id="wx-action-msg" class="bridge-feedback" role="status" aria-live="polite"></div>
    <div class="tab-content">
        <div id="wx-tab-overview" class="tab-pane active" role="tabpanel" aria-labelledby="tab-overview-link">
            <div id="wx-issue" class="alert alert-warning" role="alert" style="display:none"></div>
            <div id="wx-offline" style="display:none">
                <h4 id="wx-offline-title"></h4>
                <p id="wx-offline-help"></p>
                <div class="bridge-row">
                    <button id="btn-wx-configure" class="btn btn-primary" data-setting="enabled">{{ lang._('Open settings') }}</button>
                    <button id="btn-wx-view-logs" class="btn btn-default">{{ lang._('View logs') }}</button>
                </div>
            </div>
            <div id="wx-pair-section" style="display:none">
                <div class="bridge-qr">
                    <div>
                        <div class="bridge-frame">
                            <div id="wx-qr-idle"><i class="fa fa-qrcode" aria-hidden="true"></i>{{ lang._('No active QR code') }}</div>
                            <img id="wx-qr-img" alt="{{ lang._('WeChat linking QR code') }}" style="display:none">
                        </div>
                        <div id="wx-qr-exp" class="bridge-hint text-center"></div>
                    </div>
                    <div>
                        <h4>{{ lang._('Link WeChat') }}</h4>
                        <ol class="bridge-steps">
                            <li>{{ lang._('Generate a QR code here.') }}</li>
                            <li>{{ lang._('In WeChat, tap + and choose Scan. Point your camera at the code.') }}</li>
                            <li>{{ lang._('Confirm on your phone. Enter a verification code here if prompted.') }}</li>
                        </ol>
                        <div class="bridge-row">
                            <button id="btn-wx-qr" class="btn btn-primary">{{ lang._('Generate QR code') }}</button>
                            <button id="wx-cancel-add" class="btn btn-default" type="button" style="display:none">{{ lang._('Cancel linking') }}</button>
                            <button id="btn-wx-copy-qr-url" class="btn btn-default" style="display:none">{{ lang._('Copy QR link') }}</button>
                        </div>
                        <p id="wx-qr-state" class="bridge-hint" role="status"></p>
                        <details class="bridge-tool bridge-rule">
                            <summary>{{ lang._('WeChat requests identity verification') }}</summary>
                            <p>{{ lang._('If WeChat requires real-name verification, complete it before generating a new QR code.') }}</p>
                            <div class="bridge-row">
                                <button id="wx-realname-start" class="btn btn-default" type="button">{{ lang._('Get verification link') }}</button>
                                <a id="wx-realname-link" class="btn btn-default" target="_blank" rel="noopener noreferrer" style="display:none">{{ lang._('Open WeChat verification') }}</a>
                                <button id="wx-realname-check" class="btn btn-default" type="button" style="display:none">{{ lang._('Check verification') }}</button>
                            </div>
                            <p id="wx-realname-result" class="bridge-hint" role="status"></p>
                        </details>
                        <form id="wx-verify-panel" class="bridge-rule" style="display:none">
                            <label for="wx-verify-code">{{ lang._('Verification code') }}</label>
                            <div class="bridge-group">
                                <input id="wx-verify-code" type="text" class="form-control" autocomplete="one-time-code" required>
                                <button id="btn-wx-verify" class="btn btn-primary" type="submit">{{ lang._('Verify') }}</button>
                            </div>
                        </form>
                    </div>
                </div>
            </div>
            <div id="wx-send-section" style="display:none">
                <div class="bridge-grid">
                    <div>
                        <h4>{{ lang._('Send a message') }}</h4>
                        <form id="wx-message-form">
                            <fieldset id="wx-compose" class="bridge-fields">
                                <div>
                                    <label for="wx-send-mode">{{ lang._('Message type') }}</label>
                                    <select id="wx-send-mode" class="form-control">
                                        <option value="text">{{ lang._('Text message') }}</option>
                                        <option value="notify">{{ lang._('Notification') }}</option>
                                    </select>
                                </div>
                                <div id="wx-recipient">
                                    <label for="wx-send-to">{{ lang._('Recipient') }}</label>
                                    <input id="wx-send-to" type="text" class="form-control" aria-describedby="wx-to-help" required>
                                    <p id="wx-to-help" class="bridge-hint">{{ lang._('Enter a WeChat user ID or a remark without spaces.') }}</p>
                                </div>
                                <p id="wx-notify-hint" style="display:none">{{ lang._('Notification recipient') }} <strong id="wx-notify-target"></strong></p>
                                <div id="wx-text-fields">
                                    <label for="wx-send-text">{{ lang._('Message') }}</label>
                                    <textarea id="wx-send-text" rows="3" class="form-control" required></textarea>
                                </div>
                                <div class="bridge-row">
                                    <button id="btn-wx-send" class="btn btn-primary" type="submit">{{ lang._('Send message') }}</button>
                                    <button id="wx-check-queued" type="button" class="btn btn-default" style="display:none">{{ lang._('Check delivery') }}</button>
                                </div>
                            </fieldset>
                        </form>
                    </div>
                    <div class="bridge-side">
                        <h4>{{ lang._('Linked account') }}</h4>
                        <dl class="bridge-list">
                            <dt>{{ lang._('Account') }}</dt><dd id="wx-account">—</dd>
                            <dt>{{ lang._('User ID') }}</dt><dd id="wx-user">—</dd>
                            <dt>{{ lang._('Polling') }}</dt><dd id="wx-poll-state">—</dd>
                            <dt>{{ lang._('Session age') }}</dt><dd id="wx-session-age">—</dd>
                        </dl>
                        <button id="btn-wx-logout" class="btn btn-default btn-sm"><i class="fa fa-unlink" aria-hidden="true"></i> {{ lang._('Unlink account') }}</button>
                        <div id="wx-accounts-section" style="display:none">
                            <h4>{{ lang._('Identities') }}</h4>
                            <div id="wx-accounts" class="bridge-accounts"></div>
                            <button id="wx-add-identity" class="btn btn-default btn-sm" type="button">{{ lang._('Link another account') }}</button>
                            <p class="bridge-hint">{{ lang._('Manage iLink client apps in Tools.') }}</p>
                        </div>
                        <form id="wx-queue-form" class="bridge-rule">
                            <h4>{{ lang._('Queued messages') }} (<span id="wx-pending">—</span>)</h4>
                            <p class="bridge-hint">{{ lang._('WeChat can hold messages until a contact replies. Auto Flush retries them on reply, or you can retry now for one contact.') }}</p>
                            <label for="wx-pull-to">{{ lang._('User ID or remark') }}</label>
                            <div class="bridge-group">
                                <input id="wx-pull-to" type="text" class="form-control" required>
                                <button id="btn-wx-pull" type="submit" class="btn btn-default">{{ lang._('Retry delivery') }}</button>
                            </div>
                        </form>
                    </div>
                </div>
            </div>
            <dl id="wx-service-details" class="bridge-meta" style="display:none">
                <div><dt>{{ lang._('Contacts') }}</dt><dd id="wx-contacts">—</dd></div>
                <div><dt>{{ lang._('Last poll') }}</dt><dd id="wx-lastpoll">—</dd></div>
                <div><dt>{{ lang._('Uptime') }}</dt><dd id="wx-uptime">—</dd></div>
                <div><dt>{{ lang._('API port') }}</dt><dd id="wx-port">—</dd></div>
                <div><dt>{{ lang._('Version') }}</dt><dd id="wx-version">—</dd></div>
            </dl>
        </div>

        <div id="wx-tab-settings" class="tab-pane" role="tabpanel" aria-labelledby="tab-settings-link">
            <div id="wx-tab-settings-error" class="alert alert-danger" role="alert" style="display:none">{{ lang._('Could not load settings. Reload the page to try again.') }}</div>
            {{ partial("layout_partials/base_form",['fields':generalForm,'id':'frm_general_settings']) }}
            <div class="bridge-row bridge-rule">
                <button id="btn-wx-save" class="btn btn-primary" disabled><i class="fa fa-save" aria-hidden="true"></i> {{ lang._('Save & Apply') }}</button>
                <span id="wx-save-result" role="status">{{ lang._('Applying changes restarts the bridge if enabled.') }}</span>
            </div>
        </div>

        <div id="wx-api" class="tab-pane" role="tabpanel" aria-labelledby="tab-api-link">
            <div class="bridge-grid">
                <div>
                    <h4>{{ lang._('API access') }}</h4>
                    <p>{{ lang._('Base URL') }} <strong id="wx-api-url" class="bridge-token">—</strong></p>
                    <label for="wx-token">{{ lang._('API token') }}</label>
                    <div class="bridge-group">
                        <input id="wx-token" type="password" class="form-control bridge-token" readonly autocomplete="off" placeholder="••••••••">
                        <button id="btn-wx-token" class="btn btn-default">{{ lang._('Show') }}</button>
                        <button id="btn-wx-copy-token" class="btn btn-default">{{ lang._('Copy token') }}</button>
                    </div>
                    <p class="bridge-hint">{{ lang._('Use this bearer token for REST and event streams. Keep it private.') }}</p>
                    <p class="bridge-hint">{{ lang._('The REST API also supports image, video and file uploads, typing notifications and account-scoped requests.') }}</p>
                    <dl class="bridge-list bridge-rule bridge-token">
                        <dt>GET</dt><dd>/api/v1/status</dd>
                        <dt>POST</dt><dd>/api/v1/send</dd>
                        <dt>GET</dt><dd>/api/v1/events</dd>
                    </dl>
                </div>
                <div class="bridge-side">
                    <h4>{{ lang._('Webhook') }}</h4>
                    <strong id="wx-hook-state"></strong>
                    <p id="wx-hook-help"></p>
                    <div class="bridge-row">
                        <button id="btn-wx-webhook-test" class="btn btn-default" style="display:none">{{ lang._('Test webhook') }}</button>
                        <button class="btn btn-default" data-setting="webhook_url">{{ lang._('Webhook settings') }}</button>
                    </div>
                </div>
            </div>
        </div>

        <div id="wx-tools" class="tab-pane" role="tabpanel" aria-labelledby="tab-tools-link">
            <h4>{{ lang._('WeChat tools') }}</h4>
            <p>{{ lang._('Find contacts, check delivery and manage credentials for apps that connect through iLink.') }}</p>
            <div class="bridge-fields">
                <details class="bridge-tool">
                    <summary>{{ lang._('Contacts') }}</summary>
                    <p>{{ lang._('Contacts and delivery records use the default WeChat identity. Change the default from Overview.') }}</p>
                    <button id="wx-contacts-load" class="btn btn-default" type="button">{{ lang._('Load contacts') }}</button>
                    <div id="wx-contacts-list" class="bridge-results" aria-live="polite"></div>
                </details>
                <details class="bridge-tool">
                    <summary>{{ lang._('Recent messages') }}</summary>
                    <button id="wx-history-load" class="btn btn-default" type="button">{{ lang._('Load messages') }}</button>
                    <div id="wx-history-list" class="bridge-results" aria-live="polite"></div>
                    <button id="wx-history-older" class="btn btn-default" style="display:none" type="button">{{ lang._('Load older messages') }}</button>
                </details>
                <details class="bridge-tool">
                    <summary>{{ lang._('Delivery status') }}</summary>
                    <p>{{ lang._('Check a delivery ID returned by the API or shown after a message is queued.') }}</p>
                    <form id="wx-delivery-form" class="bridge-fields bridge-rule">
                        <div><label for="wx-delivery-id">{{ lang._('Delivery ID') }}</label><input class="form-control" id="wx-delivery-id" required maxlength="128"></div>
                        <div><button id="wx-delivery-load" class="btn btn-default" type="submit">{{ lang._('Check delivery') }}</button></div>
                    </form>
                    <div id="wx-delivery-result" class="bridge-results" aria-live="polite"></div>
                </details>
                <details class="bridge-tool">
                    <summary>{{ lang._('iLink client apps') }}</summary>
                    <p>{{ lang._('Give each app its own token and choose which linked account it can use.') }}</p>
                    <button id="wx-apps-load" class="btn btn-default" type="button">{{ lang._('Load iLink apps') }}</button>
                    <div id="wx-apps-list" class="bridge-results" aria-live="polite"></div>
                    <form id="wx-app-form" class="bridge-fields bridge-rule">
                        <div><label for="wx-app-name">{{ lang._('App name') }}</label><input class="form-control" id="wx-app-name" required maxlength="32" pattern="[A-Za-z0-9_-]+"></div>
                        <div>
                            <label for="wx-app-account">{{ lang._('WeChat identity') }}</label>
                            <select class="form-control" id="wx-app-account">
                                <option value="*">{{ lang._('All linked accounts') }}</option>
                            </select>
                        </div>
                        <div><button id="wx-app-create" class="btn btn-default" type="submit" disabled>{{ lang._('Create app token') }}</button></div>
                    </form>
                    <div id="wx-app-secret" class="bridge-fields" style="display:none"><div><label for="wx-app-token">{{ lang._('New iLink token') }}</label><input class="form-control" id="wx-app-token" readonly autocomplete="off" type="password"></div><div class="bridge-row"><button id="wx-app-copy" class="btn btn-default" type="button">{{ lang._('Copy token') }}</button> <button id="wx-app-hide" class="btn btn-default" type="button">{{ lang._('Hide token') }}</button></div><p class="bridge-hint">{{ lang._('Copy this token now. It is only returned when created.') }}</p></div>
                </details>
                <details class="bridge-tool">
                    <summary>{{ lang._('AI agent access') }}</summary>
                    <input id="wx-mcp-token" class="form-control" type="text" aria-label="{{ lang._('MCP token') }}" readonly autocomplete="off" style="display:none">
                    <p>{{ lang._('Use the MCP token for agent clients. Settings control which tools and networks can use it.') }}</p>
                    <div class="bridge-row"><button id="wx-mcp-copy" class="btn btn-default" type="button">{{ lang._('Copy MCP token') }}</button> <button class="btn btn-default" data-setting="mcp_enabled">{{ lang._('MCP settings') }}</button></div>
                </details>
            </div>
        </div>

        <div id="wx-tab-logs" class="tab-pane" role="tabpanel" aria-labelledby="tab-logs-link">
            <div class="bridge-row">
                <label for="wx-log-lines">{{ lang._('Recent lines') }}</label>
                <select id="wx-log-lines" class="form-control" style="width:auto">
                    <option>100</option><option>250</option><option>500</option>
                </select>
                <button id="btn-wx-logs-refresh" class="btn btn-default">{{ lang._('Refresh') }}</button>
                <button id="btn-wx-logs-copy" class="btn btn-default" disabled>{{ lang._('Copy logs') }}</button>
                <label><input id="wx-logs-auto" type="checkbox"> {{ lang._('Refresh every 5 seconds') }}</label>
            </div>
            <pre id="wx-log-output" class="bridge-log" tabindex="0" aria-label="{{ lang._('Service logs') }}">{{ lang._('Loading…') }}</pre>
        </div>
    </div>
</div>
