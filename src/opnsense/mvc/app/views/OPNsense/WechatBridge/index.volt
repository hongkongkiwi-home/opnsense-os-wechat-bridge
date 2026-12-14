<script>
$(document).ready(function () {
    // ---------- helpers ----------
    function esc(s) {
        return $('<div>').text(s == null ? '' : String(s)).html();
    }
    function showMsg(text, level) {
        $('#wx-action-msg')
            .removeClass('alert-success alert-danger alert-info alert-warning')
            .addClass('alert-' + (level || 'info'))
            .text(text)
            .show();
        clearTimeout(showMsg._t);
        showMsg._t = setTimeout(function () { $('#wx-action-msg').fadeOut(); }, 6000);
    }
    function renderSvg(svg) {
        var svg64 = btoa(unescape(encodeURIComponent(svg == null ? '' : String(svg))));
        return '<img src="data:image/svg+xml;base64,' + svg64 + '" style="width:230px;height:230px;display:block;">';
    }

    // ---------- state ----------
    var phase = 'idle'; // idle | qr | verifying | connected
    var loginId = null;
    var lastError = null;

    function statusPill(s) {
        if (s.logged_in && s.poll_running) return '<span class="label label-success">Linked &amp; polling</span>';
        if (s.logged_in) return '<span class="label label-warning">Linked, poller idle</span>';
        if (phase === 'qr' || phase === 'verifying') return '<span class="label label-warning">Waiting for QR login</span>';
        if (phase === 'generating') return '<span class="label label-warning">Contacting iLink…</span>';
        return '<span class="label label-danger">Not linked</span>';
    }

    function showPanel(id) {
        ['wx-qr-idle', 'wx-qr-panel', 'wx-verify-panel', 'wx-qr-generating'].forEach(function (p) {
            $('#' + p).hide();
        });
        if (id) $('#' + id).show();
    }

    // ---------- status ----------
    function loadStatus() {
        ajaxGet('/api/wechatbridge/service/status', {}, function (data) {
            if (!data || data.ok === false) {
                $('#wx-status').html('<span class="label label-danger">Daemon unreachable</span>');
                return;
            }
            var loggedIn = !!data.logged_in;
            lastError = data.last_error || null;
            $('#wx-status').html(statusPill(data));
            $('#wx-account').text(data.account_id || '—');
            $('#wx-user').text(data.user_id || '—');
            $('#wx-port').text('{{ listenPort }}' || '9511');
            $('#wx-contacts').text(data.contacts != null ? data.contacts : '—');
            $('#wx-pending').text(data.pending_total != null ? data.pending_total : '—');
            $('#wx-uptime').text(Math.round((data.uptime_s || 0) / 60) + ' min');
            $('#wx-version').text(data.version || '—');
            if (data.last_poll_at) {
                $('#wx-lastpoll').text(Math.max(0, Math.round(Date.now() / 1000 - data.last_poll_at)) + 's ago');
            } else {
                $('#wx-lastpoll').text('—');
            }
            $('#wx-lasterror').text(lastError || '').toggle(!!lastError);
            $('#btn-wx-logout').prop('disabled', !loggedIn);
            $('#btn-wx-qr').prop('disabled', !!loggedIn);

            $('#wx-pair-section').toggle(!loggedIn);
            $('#wx-send-section').toggle(loggedIn);
            if (loggedIn) {
                phase = 'connected';
                loginId = null;
                showPanel(null);
            }
            if (!loggedIn && phase === 'connected') {
                phase = 'idle';
                showPanel('wx-qr-idle');
            }
        });
    }

    // ---------- QR login ----------
    function startQr() {
        phase = 'generating';
        showPanel('wx-qr-generating');
        ajaxCall('/api/wechatbridge/service/qr', {}, function (data) {
            if (!data || data.ok === false) {
                phase = 'idle';
                showPanel('wx-qr-idle');
                showMsg((data && data.error) || 'QR login failed to start.', 'danger');
                return;
            }
            loginId = data.login_id;
            phase = 'qr';
            $('#wx-qr-box').html(renderSvg(data.qrcode_svg));
            showPanel('wx-qr-panel');
            $('#wx-qr-exp').text('expires in ' + (data.expires_in || 120) + 's — codes rotate automatically');
            pollQr();
        });
    }

    function pollQr() {
        if (!loginId || phase !== 'qr') return;
        ajaxGet('/api/wechatbridge/service/qrstatus', { login_id: loginId }, function (data) {
            if (!data || data.ok === false) return; // transient — keep polling
            if (data.qrcode_svg) {
                // iLink rotated the QR; same login continues.
                $('#wx-qr-box').html(renderSvg(data.qrcode_svg));
            }
            if (data.status === 'scanned') {
                $('#wx-qr-state').text('Scanned — confirm on the phone.');
            } else if (data.status === 'need_verifycode') {
                phase = 'verifying';
                showPanel('wx-verify-panel');
            } else if (data.status === 'expired') {
                loginId = null;
                phase = 'idle';
                showPanel('wx-qr-idle');
                showMsg(data.message || 'QR expired — start again.', 'warning');
                return;
            } else if (data.status === 'confirmed') {
                phase = 'connected';
                loginId = null;
                showMsg('WeChat login confirmed — polling started.', 'success');
                loadStatus();
                return;
            } else if (data.message) {
                $('#wx-qr-state').text(data.message);
            }
            setTimeout(pollQr, 3000);
        });
    }

    $('#btn-wx-verify').click(function () {
        var code = $('#wx-verify-code').val();
        if (!code || !loginId) { showMsg('Enter the verification code shown on the phone.', 'warning'); return; }
        ajaxCall('/api/wechatbridge/service/qrverify', { login_id: loginId, code: code }, function (data) {
            if (data && data.ok === false) { showMsg(data.error || 'Verification failed.', 'danger'); return; }
            if (data && data.status === 'confirmed') {
                phase = 'connected';
                loginId = null;
                showMsg('WeChat login confirmed — polling started.', 'success');
                loadStatus();
            } else {
                phase = 'qr';
                showPanel('wx-qr-panel');
                $('#wx-qr-state').text((data && data.message) || 'Code accepted — continuing.');
                pollQr();
            }
        });
    });

    // ---------- logs ----------
    function loadLogs() {
        var lines = $('#wx-log-lines').val() || 150;
        ajaxGet('/api/wechatbridge/service/logs?lines=' + encodeURIComponent(lines), {}, function (data) {
            if (data && data.ok) {
                $('#wx-log-output').text(data.lines || '(no log output)');
            }
        });
    }

    // ---------- form binding ----------
    mapDataToFormUI({'frm_general_settings': '/api/wechatbridge/general/get'}).done(function () {
        formatTokenizersUI();
        $('.selectpicker').selectpicker('refresh');
    });

    loadStatus();
    loadLogs();
    setInterval(loadStatus, 3000);

    // ---------- actions ----------
    $('#btn-wx-refresh').click(function () { loadStatus(); });
    $('#btn-wx-start').click(function () {
        ajaxCall('/api/wechatbridge/service/start', {}, function () { showMsg('Daemon started.', 'success'); loadStatus(); });
    });
    $('#btn-wx-stop').click(function () {
        ajaxCall('/api/wechatbridge/service/stop', {}, function () { showMsg('Daemon stopped.', 'warning'); loadStatus(); });
    });
    $('#btn-wx-restart').click(function () {
        ajaxCall('/api/wechatbridge/service/restart', {}, function () { showMsg('Daemon restarted.', 'success'); setTimeout(loadStatus, 1200); });
    });

    $('#btn-wx-save').click(function () {
        saveFormToEndpoint('/api/wechatbridge/general/set', 'frm_general_settings', function (data) {
            // The set action reports result:'saved' only on success; a
            // validation failure carries 'error' + validations — surface
            // those instead of a false success toast.
            if (!data || data.result !== 'saved') {
                var errs = (data && data.validations) ? Object.values(data.validations).join('; ') : '';
                showMsg(errs ? 'Save failed: ' + errs : ((data && data.error) || 'Save failed.'), 'danger');
                return;
            }
            ajaxCall('/api/wechatbridge/service/reconfigure', {}, function () {
                showMsg('Settings saved and daemon reconfigured.', 'success');
                loadStatus();
                loadLogs();
            });
        });
    });

    $('#btn-wx-qr').click(startQr);

    $('#btn-wx-logout').click(function () {
        if (!confirm('Unlink this device from WeChat? You will need to pair again.')) { return; }
        ajaxCall('/api/wechatbridge/service/logout', {}, function () { showMsg('Device unlinked.', 'warning'); loadStatus(); });
    });

    $('#btn-wx-token').click(function () {
        ajaxGet('/api/wechatbridge/service/token', {}, function (data) {
            if (data && data.ok) {
                $('#wx-token').val(data.token || '');
            } else {
                showMsg((data && data.error) || 'Token not found; start the daemon once.', 'danger');
            }
        });
    });

    $('#btn-wx-copy-token').click(function () {
        var val = $('#wx-token').val();
        if (val && navigator.clipboard) {
            navigator.clipboard.writeText(val);
            showMsg('API token copied.', 'info');
        }
    });

    $('#btn-wx-send').click(function () {
        var to = $('#wx-send-to').val();
        var text = $('#wx-send-text').val();
        if (!to || !text) { showMsg('Recipient and message are required.', 'warning'); return; }
        ajaxCall('/api/wechatbridge/service/sendText', { to: to, text: text }, function (data) {
            if (data && data.ok === false) { showMsg(data.error || 'Send failed.', 'danger'); return; }
            showMsg('Message sent (' + (data && data.message_id ? data.message_id : 'ok') + ').', 'success');
            $('#wx-send-text').val('');
        });
    });

    $('#btn-wx-pull').click(function () {
        var to = $('#wx-pull-to').val();
        if (!to) { showMsg('Recipient is required.', 'warning'); return; }
        ajaxCall('/api/wechatbridge/service/pull', { to: to }, function (data) {
            if (data && data.ok === false) { showMsg(data.error || 'Pull failed.', 'danger'); return; }
            showMsg('Buffered messages flushed' + (data && data.flushed != null ? ' (' + data.flushed + ')' : '') + '.', 'success');
        });
    });

    $('#btn-wx-notify').click(function () {
        var text = $('#wx-notify-text').val();
        if (!text) { showMsg('Notification text is required.', 'warning'); return; }
        ajaxCall('/api/wechatbridge/service/notify', { text: text }, function (data) {
            if (data && data.ok === false) { showMsg(data.error || 'Notify failed.', 'danger'); return; }
            // `target` is the resolved recipient when the daemon reports one;
            // otherwise the plain confirmation stands alone.
            showMsg('Notification sent' + (data && data.target ? ' to ' + data.target : '') + '.', 'success');
            $('#wx-notify-text').val('');
        });
    });

    $('#btn-wx-webhook-test').click(function () {
        ajaxCall('/api/wechatbridge/service/webhookTest', {}, function (data) {
            showMsg(data && data.ok !== false ? 'Test event dispatched to the webhook URL.' : 'Dispatch failed.', data && data.ok !== false ? 'success' : 'danger');
        });
    });

    $('#btn-wx-logs-refresh').click(loadLogs);
});
</script>

<div id="wx-action-msg" class="alert alert-info" style="display:none; margin:15px 15px 0 15px;"></div>

<div class="content-box" style="padding:15px;">
    <div style="display:flex; flex-wrap:wrap; justify-content:space-between; align-items:center; gap:8px; margin-bottom:14px;">
        <div style="display:flex; flex-wrap:wrap; gap:6px;">
            <button id="btn-wx-start" class="btn btn-success btn-sm"><i class="fa fa-play"></i> {{ lang._('Start') }}</button>
            <button id="btn-wx-restart" class="btn btn-warning btn-sm"><i class="fa fa-refresh"></i> {{ lang._('Restart') }}</button>
            <button id="btn-wx-stop" class="btn btn-danger btn-sm"><i class="fa fa-stop"></i> {{ lang._('Stop') }}</button>
        </div>
        <button id="btn-wx-refresh" class="btn btn-default btn-sm"><i class="fa fa-sync"></i> {{ lang._('Refresh') }}</button>
    </div>

    <div id="wx-lasterror" class="alert alert-danger" style="display:none;"></div>

    <div class="row" style="margin-bottom:4px;">
        <div class="col-md-6">
            <table class="table table-condensed table-striped">
                <tbody>
                    <tr><td style="width:35%"><strong>{{ lang._('Bridge status') }}</strong></td><td id="wx-status">-</td></tr>
                    <tr><td><strong>{{ lang._('WeChat account') }}</strong></td><td id="wx-account" style="word-break:break-all;">-</td></tr>
                    <tr><td><strong>{{ lang._('User ID') }}</strong></td><td id="wx-user" style="word-break:break-all;">-</td></tr>
                    <tr><td><strong>{{ lang._('API port') }}</strong></td><td id="wx-port">-</td></tr>
                </tbody>
            </table>
        </div>
        <div class="col-md-6">
            <table class="table table-condensed table-striped">
                <tbody>
                    <tr><td style="width:35%"><strong>{{ lang._('Contacts') }}</strong></td><td id="wx-contacts">-</td></tr>
                    <tr><td><strong>{{ lang._('Buffered outbound') }}</strong></td><td id="wx-pending">-</td></tr>
                    <tr><td><strong>{{ lang._('Last poll') }}</strong></td><td id="wx-lastpoll">-</td></tr>
                    <tr><td><strong>{{ lang._('Uptime') }}</strong></td><td id="wx-uptime">-</td></tr>
                    <tr><td><strong>{{ lang._('Daemon version') }}</strong></td><td id="wx-version">-</td></tr>
                </tbody>
            </table>
        </div>
    </div>

    <hr />
    <div id="wx-pair-section">
        <h4>{{ lang._('Link a WeChat account') }} <small class="text-muted" style="font-weight:400;">{{ lang._('(WeChat → scan the QR)') }}</small></h4>
        <div id="wx-qr-idle" class="text-muted" style="margin-top:10px;">
            {{ lang._('Not linked. Click "New QR" and scan it with WeChat on your phone.') }}
        </div>
        <div id="wx-qr-generating" style="margin-top:10px; display:none;">
            <span class="glyphicon glyphicon-refresh"></span> {{ lang._('Requesting a QR login session from iLink…') }}
        </div>
        <div class="row" id="wx-qr-panel" style="display:none;">
            <div class="col-md-6">
                <p class="help-block" style="margin-bottom:8px;">
                    <strong>1.</strong> {{ lang._('On the phone: open WeChat.') }}
                    <strong>2.</strong> {{ lang._('Scan the QR below.') }}
                    <strong>3.</strong> {{ lang._('Confirm on the phone (a verification code may be requested).') }}
                </p>
                <div id="wx-qr-box" style="background:#fff; padding:12px; border-radius:12px; display:inline-block; box-shadow:0 6px 18px rgba(0,0,0,.25);">
                    <div class="text-muted">{{ lang._('No QR yet.') }}</div>
                </div>
                <div id="wx-qr-state" class="text-muted" style="margin-top:8px;"></div>
                <div style="margin-top:8px;">
                    <button id="btn-wx-qr" class="btn btn-primary btn-sm"><i class="fa fa-qrcode"></i> {{ lang._('New QR') }}</button>
                    <span id="wx-qr-exp" class="text-muted" style="margin-left:8px;"></span>
                </div>
            </div>
        </div>
        <div class="row" id="wx-verify-panel" style="display:none;">
            <div class="col-md-6">
                <p class="help-block" style="margin-bottom:8px;">
                    {{ lang._('Enter the verification code shown on the phone to finish linking.') }}
                </p>
                <div class="input-group" style="max-width:360px;">
                    <input id="wx-verify-code" type="text" class="form-control" placeholder="123456" />
                    <span class="input-group-btn">
                        <button id="btn-wx-verify" class="btn btn-primary">{{ lang._('Verify') }}</button>
                    </span>
                </div>
                <div style="margin-top:16px;">
                    <button id="btn-wx-logout" class="btn btn-danger btn-sm" disabled><i class="fa fa-unlink"></i> {{ lang._('Unlink device') }}</button>
                </div>
            </div>
        </div>
    </div>

    <div id="wx-send-section" style="display:none;">
        <hr />
        <h4>{{ lang._('Send a message') }}</h4>
        <div class="input-group" style="max-width:520px;">
            <span class="input-group-addon">{{ lang._('To') }}</span>
            <input id="wx-send-to" type="text" class="form-control" placeholder="{{ lang._('user ID or remark (no spaces)') }}" />
        </div>
        <div class="input-group" style="max-width:520px; margin-top:6px;">
            <span class="input-group-addon">{{ lang._('Text') }}</span>
            <input id="wx-send-text" type="text" class="form-control" placeholder="{{ lang._('Test message from your router') }}" />
            <span class="input-group-btn">
                <button id="btn-wx-send" class="btn btn-primary">{{ lang._('Send') }}</button>
            </span>
        </div>
        <div class="input-group" style="max-width:520px; margin-top:10px;">
            <span class="input-group-addon">{{ lang._('Flush buffered for') }}</span>
            <input id="wx-pull-to" type="text" class="form-control" placeholder="{{ lang._('user ID or remark (no spaces)') }}" />
            <span class="input-group-btn">
                <button id="btn-wx-pull" class="btn btn-default" title="{{ lang._('Deliver messages buffered by the 10-message limit') }}">{{ lang._('Pull') }}</button>
            </span>
        </div>
        <div class="input-group" style="max-width:520px; margin-top:10px;">
            <span class="input-group-addon">{{ lang._('Notify') }}</span>
            <input id="wx-notify-text" type="text" class="form-control" placeholder="{{ lang._('Push an alert to the notify target (or filehelper)') }}" />
            <span class="input-group-btn">
                <button id="btn-wx-notify" class="btn btn-default">{{ lang._('Notify') }}</button>
            </span>
        </div>
        <p class="help-block" style="max-width:640px; margin-top:12px;">
            {{ lang._('Recipients entered here travel through the configd action and must be 1-128 chars of [A-Za-z0-9_@.:-] (no spaces). Contact display names may contain spaces — address them by user ID (see Contacts). Message text is base64-encoded end to end and never touches the shell.') }}
        </p>
        <p class="help-block" style="max-width:640px; margin-top:12px;">
            {{ lang._('Push alerts from cron or shell: System → Settings → Cron → add a job with command /usr/local/sbin/configctl and parameters wechatbridge notify "nightly health ping" (delivered to the Notify Target from Settings, default filehelper). Scripts can call the same configd action directly.') }}
        </p>
    </div>

    <hr />
    <h4>{{ lang._('API token & webhook') }}</h4>
    <div class="row">
        <div class="col-md-6">
            <p class="text-muted">{{ lang._('Bearer token for the REST API on http://&lt;router-ip&gt;:&lt;port&gt;/api/v1/... (full reference in the repo README).') }}</p>
            <div class="input-group" style="max-width:460px;">
                <input id="wx-token" type="text" class="form-control" readonly placeholder="••••••••" style="font-family:ui-monospace,SFMono-Regular,Menlo,monospace;" />
                <span class="input-group-btn">
                    <button id="btn-wx-token" class="btn btn-default">{{ lang._('Show') }}</button>
                    <button id="btn-wx-copy-token" class="btn btn-default" title="{{ lang._('Copy') }}"><i class="fa fa-copy"></i></button>
                </span>
            </div>
        </div>
        <div class="col-md-6" style="padding-top:24px;">
            <button id="btn-wx-webhook-test" class="btn btn-default btn-sm">{{ lang._('Test webhook') }}</button>
        </div>
    </div>
</div>

<div class="content-box" style="padding:15px; margin-top:15px;">
    <ul class="nav nav-tabs" role="tablist">
        <li class="active"><a id="tab-settings-link" href="#wx-settings" role="tab" data-toggle="tab">{{ lang._('Settings') }}</a></li>
        <li><a id="tab-logs-link" href="#wx-logs" role="tab" data-toggle="tab">{{ lang._('Logs') }}</a></li>
    </ul>
    <div class="tab-content tab-content">
        <div id="wx-settings" class="tab-pane fade in active" style="padding:15px 0 0 0;">
            {{ partial("layout_partials/base_form",['fields':generalForm,'id':'frm_general_settings']) }}
            <div style="margin-top:12px; padding-top:10px; border-top:1px solid rgba(148,163,184,0.2);">
                <button id="btn-wx-save" class="btn btn-primary"><i class="fa fa-save"></i> {{ lang._('Save & Apply') }}</button>
            </div>
        </div>
        <div id="wx-logs" class="tab-pane fade" style="padding:15px 0 0 0;">
            <div style="display:flex; flex-wrap:wrap; gap:8px; align-items:center; margin-bottom:12px;">
                <select id="wx-log-lines" class="form-control" style="width:auto;">
                    <option value="100">100 {{ lang._('lines') }}</option>
                    <option value="250">250 {{ lang._('lines') }}</option>
                    <option value="500">500 {{ lang._('lines') }}</option>
                </select>
                <button id="btn-wx-logs-refresh" class="btn btn-default"><i class="fa fa-refresh"></i> {{ lang._('Refresh') }}</button>
            </div>
            <pre id="wx-log-output" style="background:rgba(15,23,42,0.72); color:#e2e8f0; border:1px solid rgba(148,163,184,0.24); border-radius:6px; padding:12px; max-height:460px; overflow:auto; font-family:ui-monospace,SFMono-Regular,Menlo,monospace; font-size:12px; white-space:pre-wrap; word-break:break-word;">{{ lang._('Loading...') }}</pre>
        </div>
    </div>
</div>
