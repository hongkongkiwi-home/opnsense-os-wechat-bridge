{# OPNsense WeChat Bridge (os-wechat-bridge) #}
<style>
.wx-header {
    display: flex; flex-wrap: wrap; justify-content: space-between; align-items: center;
    gap: 12px; margin-bottom: 14px;
}
.wx-title-wrap { display: flex; flex-wrap: wrap; align-items: center; gap: 8px; min-width: 0; }
.wx-title { margin: 0; font-size: 20px; font-weight: 700; display: inline-flex; align-items: center; gap: 8px; }
.wx-title i { color: #22c55e; }
.wx-actions { display: flex; flex-wrap: wrap; gap: 6px; align-items: center; }

.wx-badge {
    display: inline-flex; align-items: center; gap: 6px; padding: 3px 9px; border-radius: 999px;
    font-size: 11.5px; font-weight: 600; line-height: 1.3; white-space: nowrap;
}
.wx-badge-ok { background: rgba(34, 197, 94, 0.16); color: #22c55e; border: 1px solid rgba(34, 197, 94, 0.38); }
.wx-badge-warn { background: rgba(245, 158, 11, 0.16); color: #f59e0b; border: 1px solid rgba(245, 158, 11, 0.40); }
.wx-badge-err { background: rgba(239, 68, 68, 0.16); color: #ef4444; border: 1px solid rgba(239, 68, 68, 0.40); }
.wx-badge-info { background: rgba(56, 189, 248, 0.16); color: #38bdf8; border: 1px solid rgba(56, 189, 248, 0.38); }
.wx-badge-muted { background: rgba(148, 163, 184, 0.12); color: #9ca3af; border: 1px solid rgba(148, 163, 184, 0.28); }
.wx-dot { width: 7px; height: 7px; border-radius: 50%; display: inline-block; flex-shrink: 0; background: currentColor; }
.wx-dot.ok { box-shadow: 0 0 0 3px rgba(34, 197, 94, 0.22); }
.wx-dot.warn { box-shadow: 0 0 0 3px rgba(245, 158, 11, 0.24); }
.wx-dot.err { box-shadow: 0 0 0 3px rgba(239, 68, 68, 0.24); }
.wx-dot.muted { opacity: 0.7; }

.wx-chip {
    font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-size: 11.5px;
    padding: 3px 9px; border-radius: 999px;
    background: rgba(148, 163, 184, 0.12); border: 1px solid rgba(148, 163, 184, 0.28);
}
.wx-mono { font-family: ui-monospace, SFMono-Regular, Menlo, monospace; }

.wx-cards {
    display: grid; grid-template-columns: repeat(4, minmax(0, 1fr));
    gap: 12px; margin-bottom: 16px; font-variant-numeric: tabular-nums;
}
@media (max-width: 1180px) { .wx-cards { grid-template-columns: repeat(2, minmax(0, 1fr)); } }
@media (max-width: 560px) { .wx-cards { grid-template-columns: 1fr; } }
.wx-card {
    border: 1px solid rgba(148, 163, 184, 0.24); border-radius: 8px;
    padding: 13px 15px; background: rgba(148, 163, 184, 0.06);
    min-width: 0; display: flex; flex-direction: column; gap: 6px;
}
.wx-card-label {
    font-size: 11px; font-weight: 700; text-transform: uppercase;
    letter-spacing: 0.05em; opacity: 0.72; display: flex; align-items: center; gap: 6px;
}
.wx-card-label i { color: #38bdf8; opacity: 0.9; }
.wx-card-value {
    font-size: 19px; font-weight: 700; line-height: 1.3;
    overflow: hidden; text-overflow: ellipsis; white-space: nowrap;
}
.wx-card-sub {
    font-size: 12px; opacity: 0.80; line-height: 1.35;
    overflow: hidden; text-overflow: ellipsis; white-space: nowrap;
}

.wx-alert-banner {
    display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between;
    gap: 10px; padding: 10px 14px; border-radius: 8px; margin-bottom: 14px;
    background: rgba(239, 68, 68, 0.12); border: 1px solid rgba(239, 68, 68, 0.38); color: #ef4444;
}
.wx-alert-body { display: flex; align-items: center; gap: 8px; font-weight: 600; font-size: 13px; min-width: 0; word-break: break-word; }

.wx-section-card {
    border: 1px solid rgba(148, 163, 184, 0.24); border-radius: 10px;
    background: rgba(148, 163, 184, 0.04); padding: 16px; margin-bottom: 14px;
}
.wx-connect-card {
    border: 1px solid rgba(34, 197, 94, 0.36); border-radius: 10px;
    background: rgba(34, 197, 94, 0.05); padding: 16px; margin-bottom: 14px;
}
.wx-section-hdr {
    display: flex; flex-wrap: wrap; justify-content: space-between; align-items: center;
    gap: 8px; margin-bottom: 12px; padding-bottom: 10px;
    border-bottom: 1px solid rgba(148, 163, 184, 0.18);
}
.wx-section-hdr h4 { margin: 0; font-size: 14.5px; font-weight: 700; display: flex; align-items: center; gap: 8px; }
.wx-section-hdr h4 i { color: #22c55e; }

.wx-pair-grid { display: grid; grid-template-columns: 270px minmax(0, 1fr); gap: 20px; align-items: start; }
@media (max-width: 768px) { .wx-pair-grid { grid-template-columns: 1fr; } }

.wx-qr-stage { display: flex; flex-direction: column; align-items: center; gap: 8px; }
.wx-qr-frame {
    width: 248px; height: 248px; background: #ffffff; color: #475569;
    padding: 14px; border-radius: 12px;
    border: 1px solid rgba(148, 163, 184, 0.35);
    box-shadow: 0 6px 18px rgba(0, 0, 0, 0.18);
    display: flex; align-items: center; justify-content: center; text-align: center;
}
.wx-qr-placeholder { display: flex; flex-direction: column; align-items: center; gap: 8px; font-size: 12.5px; color: #475569; padding: 10px; }
.wx-qr-placeholder i { font-size: 40px; color: #94a3b8; }

.wx-steps { margin: 0 0 14px 0; padding-left: 18px; line-height: 1.7; font-size: 13px; }
.wx-pair-actions { display: flex; flex-wrap: wrap; align-items: center; gap: 8px; margin-bottom: 12px; }

.wx-two-col { display: grid; grid-template-columns: repeat(2, minmax(0, 1fr)); gap: 14px; margin-bottom: 14px; }
@media (max-width: 900px) { .wx-two-col { grid-template-columns: 1fr; } }
.wx-two-col > .wx-section-card { margin-bottom: 0; }

.wx-field-stack { display: flex; flex-direction: column; gap: 10px; }
.wx-hint { font-size: 12px; opacity: 0.78; line-height: 1.45; margin: 6px 0 0 0; }

.wx-endpoint-list { display: flex; flex-direction: column; gap: 6px; margin-top: 10px; }
.wx-endpoint-row {
    display: flex; align-items: center; gap: 8px; flex-wrap: wrap; font-size: 12px;
    padding: 5px 9px; border-radius: 6px; background: rgba(148, 163, 184, 0.08);
    border: 1px solid rgba(148, 163, 184, 0.16);
}
.wx-method {
    font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-size: 10.5px;
    font-weight: 700; padding: 1px 6px; border-radius: 4px;
    background: rgba(56, 189, 248, 0.16); color: #38bdf8;
}

.wx-toolbar { display: flex; flex-wrap: wrap; gap: 8px; align-items: center; margin-bottom: 12px; }
.wx-log {
    background: rgba(15, 23, 42, 0.78); color: #e2e8f0;
    border: 1px solid rgba(148, 163, 184, 0.24); border-radius: 8px;
    padding: 12px; max-height: 460px; overflow: auto;
    font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
    font-size: 12px; white-space: pre-wrap; word-break: break-word;
}
.wx-save-bar {
    margin-top: 14px; padding-top: 12px;
    border-top: 1px solid rgba(148, 163, 184, 0.20);
    display: flex; align-items: center; gap: 10px;
}
</style>

<script>
$(document).ready(function () {
    // ---------- helpers ----------
    function esc(s) {
        return $('<div>').text(s == null ? '' : String(s)).html();
    }
    // OPNsense Response::send() HTML-escapes browser JSON responses via htmlspecialchars(..., ENT_NOQUOTES).
    function decodeHtmlEntities(str) {
        if (str == null) return '';
        var ta = document.createElement('textarea');
        ta.innerHTML = String(str);
        return ta.value;
    }
    function showMsg(text, level) {
        $('#wx-action-msg')
            .removeClass('alert-success alert-danger alert-info alert-warning')
            .addClass('alert-' + (level || 'info'))
            .text(decodeHtmlEntities(text))
            .show();
        clearTimeout(showMsg._t);
        showMsg._t = setTimeout(function () { $('#wx-action-msg').fadeOut(); }, 6000);
    }
    function copyText(val, okMsg) {
        if (!val) return;
        if (navigator.clipboard && navigator.clipboard.writeText) {
            navigator.clipboard.writeText(val).then(function () { showMsg(okMsg, 'info'); });
            return;
        }
        var ta = document.createElement('textarea');
        ta.value = val;
        document.body.appendChild(ta);
        ta.select();
        document.execCommand('copy');
        document.body.removeChild(ta);
        showMsg(okMsg, 'info');
    }
    function badgeHtml(cls, dotCls, text) {
        return '<span class="wx-badge ' + cls + '"><span class="wx-dot ' + dotCls + '"></span>' + esc(text) + '</span>';
    }
    function humanAge(secs) {
        if (secs == null) return '—';
        if (secs < 60) return Math.round(secs) + 's';
        if (secs < 3600) return Math.round(secs / 60) + 'm';
        if (secs < 86400) return Math.round(secs / 3600) + 'h';
        return Math.round(secs / 86400) + 'd';
    }
    function renderQr(data) {
        var b64 = data && data.qrcode_svg_b64;
        if (!b64 && data && data.qrcode_svg) {
            b64 = btoa(unescape(encodeURIComponent(decodeHtmlEntities(data.qrcode_svg))));
        }
        if (!b64) return '';
        return '<img src="data:image/svg+xml;base64,' + esc(b64) + '" alt="WeChat login QR code" style="width:220px;height:220px;display:block;">';
    }

    // ---------- state ----------
    var phase = 'idle'; // idle | generating | qr | verifying | connected
    var loginId = null;
    var qrUrl = null;
    var qrExpiresAt = 0;
    var qrGen = 0;
    var qrPollInFlight = false;
    var listenPort = '{{ listenPort }}' || '9511';

    function showQrStage(id) {
        ['wx-qr-idle', 'wx-qr-generating', 'wx-qr-panel'].forEach(function (p) {
            $('#' + p).toggle(p === id);
        });
    }
    function statusBadge(s) {
        if (s.logged_in && s.poll_running) return badgeHtml('wx-badge-ok', 'ok', 'Linked & polling');
        if (s.logged_in) return badgeHtml('wx-badge-warn', 'warn', 'Linked, poller idle');
        if (phase === 'qr' || phase === 'verifying') return badgeHtml('wx-badge-warn', 'warn', 'Waiting for QR login');
        if (phase === 'generating') return badgeHtml('wx-badge-warn', 'warn', 'Contacting iLink…');
        return badgeHtml('wx-badge-err', 'err', 'Not linked');
    }
    function updateQrCountdown() {
        if (!qrExpiresAt || (phase !== 'qr' && phase !== 'verifying')) {
            $('#wx-qr-exp').text('').hide();
            return;
        }
        var rem = Math.max(0, Math.ceil((qrExpiresAt - Date.now()) / 1000));
        $('#wx-qr-exp').text(rem > 0 ? ('Expires in ' + rem + 's') : 'Refreshing QR…').show();
    }
    setInterval(updateQrCountdown, 1000);

    // ---------- status ----------
    function loadStatus() {
        ajaxGet('/api/wechatbridge/service/status', {}, function (data) {
            if (!data || data.ok === false) {
                var downBadge = badgeHtml('wx-badge-err', 'err', 'Daemon unreachable');
                $('#wx-status-pill').html(downBadge);
                $('#wx-status').html(downBadge);
                $('#wx-poll-state').html(badgeHtml('wx-badge-muted', 'muted', 'Stopped'));
                $('#wx-account').text('—').attr('title', '');
                $('#wx-user').text('—').attr('title', '');
                $('#wx-lastpoll').text('—');
                $('#wx-uptime').text('—');
                $('#wx-contacts').text('—');
                $('#wx-pending').text('—');
                $('#wx-session-age').text('—');
                $('#wx-lasterror').hide();
                $('#btn-wx-logout').prop('disabled', true);
                $('#btn-wx-qr').prop('disabled', true);
                return;
            }
            var loggedIn = !!data.logged_in;
            var lastError = decodeHtmlEntities(data.last_error || '');
            var accountId = decodeHtmlEntities(data.account_id || '') || '—';
            var userId = decodeHtmlEntities(data.user_id || '') || '—';
            var pill = statusBadge(data);

            $('#wx-status-pill').html(pill);
            $('#wx-status').html(pill);
            $('#wx-version-pill').text('v' + (decodeHtmlEntities(data.version) || '0.1.0'));
            $('#wx-port-chip').text(':' + listenPort);
            $('#wx-api-url').text(window.location.hostname + ':' + listenPort);

            $('#wx-account').text(accountId).attr('title', accountId === '—' ? '' : accountId);
            $('#wx-user').text(userId).attr('title', userId === '—' ? '' : userId);

            if (data.poll_running) {
                $('#wx-poll-state').html(badgeHtml('wx-badge-ok', 'ok', 'Active'));
            } else if (loggedIn) {
                $('#wx-poll-state').html(badgeHtml('wx-badge-warn', 'warn', 'Idle'));
            } else {
                $('#wx-poll-state').html(badgeHtml('wx-badge-muted', 'muted', 'Inactive'));
            }

            $('#wx-lastpoll').text(data.last_poll_at ? (humanAge(Math.max(0, Date.now() / 1000 - data.last_poll_at)) + ' ago') : '—');
            $('#wx-uptime').text(humanAge(data.uptime_s || 0));
            $('#wx-contacts').text(data.contacts != null ? data.contacts : '—');

            var pending = data.pending_total != null ? data.pending_total : 0;
            $('#wx-pending').text(data.pending_total != null ? pending : '—')
                .css('color', pending > 0 ? '#f59e0b' : '');
            $('#wx-session-age').text(humanAge(data.session_age_s));

            if (lastError) {
                $('#wx-lasterror-text').text(lastError);
                $('#btn-wx-relink').toggle(/session expired/i.test(lastError));
                $('#wx-lasterror').show();
            } else {
                $('#wx-lasterror').hide();
            }

            $('#btn-wx-logout').prop('disabled', !loggedIn);
            $('#btn-wx-qr').prop('disabled', !!loggedIn || phase === 'generating');
            $('#wx-pair-section').toggle(!loggedIn);
            $('#wx-send-section').toggle(loggedIn);

            if (loggedIn && phase !== 'connected') {
                phase = 'connected';
                loginId = null;
                qrUrl = null;
                qrExpiresAt = 0;
                qrGen++;
                $('#wx-verify-panel').hide();
                $('#btn-wx-copy-qr-url').hide();
                showQrStage('wx-qr-idle');
            } else if (!loggedIn && phase === 'connected') {
                phase = 'idle';
                showQrStage('wx-qr-idle');
            }
        });
    }

    // ---------- QR login ----------
    function startQr() {
        qrGen++;
        var gen = qrGen;
        phase = 'generating';
        loginId = null;
        qrUrl = null;
        qrExpiresAt = 0;
        $('#wx-verify-panel').hide();
        $('#btn-wx-copy-qr-url').hide();
        $('#btn-wx-qr').prop('disabled', true);
        $('#wx-qr-state').text('');
        showQrStage('wx-qr-generating');
        updateQrCountdown();

        ajaxCall('/api/wechatbridge/service/qr', {}, function (data) {
            if (gen !== qrGen) return;
            $('#btn-wx-qr').prop('disabled', false);
            var imgHtml = renderQr(data);
            if (!data || data.ok === false || !imgHtml) {
                phase = 'idle';
                showQrStage('wx-qr-idle');
                showMsg(decodeHtmlEntities((data && data.error) || 'QR login failed to start.'), 'danger');
                return;
            }
            loginId = decodeHtmlEntities(data.login_id);
            qrUrl = decodeHtmlEntities(data.qrcode_url || '');
            phase = 'qr';
            qrExpiresAt = Date.now() + ((data.expires_in || 300) * 1000);
            $('#wx-qr-box').html(imgHtml);
            showQrStage('wx-qr-panel');
            $('#btn-wx-copy-qr-url').toggle(!!qrUrl);
            $('#wx-qr-state').text('Waiting for scan in WeChat…');
            updateQrCountdown();
            pollQr(gen);
        });
    }

    function pollQr(gen) {
        if (gen !== qrGen || !loginId || phase !== 'qr' || qrPollInFlight) return;
        qrPollInFlight = true;
        ajaxGet('/api/wechatbridge/service/qrstatus', { login_id: loginId }, function (data) {
            qrPollInFlight = false;
            if (gen !== qrGen || phase !== 'qr') return;

            if (!data || data.ok === false) {
                var err = decodeHtmlEntities((data && data.error) || '');
                if (/unknown or expired login_id|canceled/i.test(err)) {
                    loginId = null;
                    qrUrl = null;
                    qrExpiresAt = 0;
                    phase = 'idle';
                    showQrStage('wx-qr-idle');
                    $('#btn-wx-copy-qr-url').hide();
                    updateQrCountdown();
                    showMsg(err || 'QR login ended — generate a new QR.', 'warning');
                    return;
                }
                $('#wx-qr-state').text(err ? ('Poll hiccup (' + err + ') — retrying…') : 'Poll hiccup — retrying…');
                setTimeout(function () { pollQr(gen); }, 3000);
                return;
            }

            var rotatedHtml = renderQr(data);
            if (rotatedHtml) {
                loginId = decodeHtmlEntities(data.login_id || loginId);
                if (data.qrcode_url) {
                    qrUrl = decodeHtmlEntities(data.qrcode_url);
                    $('#btn-wx-copy-qr-url').show();
                }
                $('#wx-qr-box').html(rotatedHtml);
                showQrStage('wx-qr-panel');
                qrExpiresAt = Date.now() + ((data.expires_in || 300) * 1000);
                $('#wx-qr-state').text(decodeHtmlEntities(data.message) || 'QR refreshed — scan the new QR.');
                updateQrCountdown();
                setTimeout(function () { pollQr(gen); }, 2000);
                return;
            }

            if (data.status === 'scanned') {
                $('#wx-qr-state').text('Scanned — confirm login on your phone.');
            } else if (data.status === 'need_verifycode') {
                phase = 'verifying';
                $('#wx-qr-state').text('Verification code required.');
                $('#wx-verify-panel').show();
                $('#wx-verify-code').focus();
                return;
            } else if (data.status === 'expired') {
                loginId = null;
                qrUrl = null;
                qrExpiresAt = 0;
                phase = 'idle';
                showQrStage('wx-qr-idle');
                $('#btn-wx-copy-qr-url').hide();
                updateQrCountdown();
                showMsg(decodeHtmlEntities(data.message) || 'QR expired — generate a new one.', 'warning');
                return;
            } else if (data.status === 'confirmed') {
                phase = 'connected';
                loginId = null;
                qrUrl = null;
                qrExpiresAt = 0;
                qrGen++;
                $('#wx-verify-panel').hide();
                $('#btn-wx-copy-qr-url').hide();
                updateQrCountdown();
                showMsg('WeChat login confirmed — polling started.', 'success');
                loadStatus();
                return;
            } else if (data.message) {
                $('#wx-qr-state').text(decodeHtmlEntities(data.message));
            }
            setTimeout(function () { pollQr(gen); }, 2000);
        });
    }

    function submitVerify() {
        var code = ($('#wx-verify-code').val() || '').trim();
        if (!code || !loginId) {
            showMsg('Enter the verification code shown on the phone.', 'warning');
            return;
        }
        var gen = qrGen;
        ajaxCall('/api/wechatbridge/service/qrverify', { login_id: loginId, code: code }, function (data) {
            if (gen !== qrGen) return;
            if (data && data.ok === false) {
                showMsg(decodeHtmlEntities(data.error) || 'Verification failed.', 'danger');
                return;
            }
            if (data && data.status === 'confirmed') {
                phase = 'connected';
                loginId = null;
                qrUrl = null;
                qrExpiresAt = 0;
                qrGen++;
                $('#wx-verify-panel').hide();
                $('#wx-verify-code').val('');
                updateQrCountdown();
                showMsg('WeChat login confirmed — polling started.', 'success');
                loadStatus();
                return;
            }
            var rotatedHtml = renderQr(data);
            if (rotatedHtml) {
                $('#wx-qr-box').html(rotatedHtml);
                showQrStage('wx-qr-panel');
            }
            phase = 'qr';
            $('#wx-verify-panel').hide();
            $('#wx-qr-state').text(decodeHtmlEntities((data && data.message) || 'Code accepted — continuing.'));
            pollQr(gen);
        });
    }

    // ---------- logs ----------
    function loadLogs() {
        var lines = $('#wx-log-lines').val() || 150;
        ajaxGet('/api/wechatbridge/service/logs?lines=' + encodeURIComponent(lines), {}, function (data) {
            if (data && data.ok) {
                $('#wx-log-output').text(decodeHtmlEntities(data.lines) || '(no log output)');
            }
        });
    }
    setInterval(function () {
        if ($('#wx-logs-auto').is(':checked') && $('#wx-tab-logs').hasClass('active')) {
            loadLogs();
        }
    }, 5000);

    // ---------- form binding ----------
    mapDataToFormUI({ 'frm_general_settings': '/api/wechatbridge/general/get' }).done(function (data) {
        if (data && data.frm_general_settings && data.frm_general_settings.general && data.frm_general_settings.general.listen_port) {
            listenPort = String(data.frm_general_settings.general.listen_port);
        }
        formatTokenizersUI();
        $('.selectpicker').selectpicker('refresh');
    });

    loadStatus();
    loadLogs();
    setInterval(loadStatus, 3000);

    // ---------- actions ----------
    $('#btn-wx-refresh').click(loadStatus);
    $('#btn-wx-start').click(function () {
        ajaxCall('/api/wechatbridge/service/start', {}, function () {
            showMsg('Daemon started.', 'success');
            setTimeout(loadStatus, 600);
        });
    });
    $('#btn-wx-stop').click(function () {
        ajaxCall('/api/wechatbridge/service/stop', {}, function () {
            showMsg('Daemon stopped.', 'warning');
            setTimeout(loadStatus, 400);
        });
    });
    $('#btn-wx-restart').click(function () {
        ajaxCall('/api/wechatbridge/service/restart', {}, function () {
            showMsg('Daemon restarted.', 'success');
            setTimeout(loadStatus, 1200);
        });
    });

    $('#btn-wx-save').click(function () {
        saveFormToEndpoint('/api/wechatbridge/general/set', 'frm_general_settings', function (data) {
            if (!data || data.result !== 'saved') {
                var errs = (data && data.validations) ? Object.values(data.validations).join('; ') : '';
                showMsg(errs ? 'Save failed: ' + errs : ((data && data.error) || 'Save failed.'), 'danger');
                return;
            }
            var newPort = $('#general\\.listen_port').val();
            if (newPort) listenPort = String(newPort);
            ajaxCall('/api/wechatbridge/service/reconfigure', {}, function () {
                showMsg('Settings saved and daemon reconfigured.', 'success');
                loadStatus();
                loadLogs();
            });
        });
    });

    $('#btn-wx-qr').click(startQr);
    $('#btn-wx-relink').click(function () {
        $('a[href="#wx-tab-overview"]').tab('show');
        startQr();
    });
    $('#btn-wx-copy-qr-url').click(function () {
        copyText(qrUrl, 'QR link copied.');
    });
    $('#btn-wx-verify').click(submitVerify);
    $('#wx-verify-code').on('keypress', function (e) {
        if (e.which === 13) { e.preventDefault(); submitVerify(); }
    });

    $('#btn-wx-logout').click(function () {
        if (!confirm('Unlink this device from WeChat? You will need to pair again.')) return;
        qrGen++;
        ajaxCall('/api/wechatbridge/service/logout', {}, function () {
            showMsg('Device unlinked.', 'warning');
            loadStatus();
        });
    });

    $('#btn-wx-token').click(function () {
        var $tok = $('#wx-token');
        if ($tok.attr('type') === 'text' && $tok.val()) {
            $tok.attr('type', 'password');
            $(this).text('Show');
            return;
        }
        ajaxGet('/api/wechatbridge/service/token', {}, function (data) {
            if (data && data.ok) {
                $tok.val(decodeHtmlEntities(data.token || '')).attr('type', 'text');
                $('#btn-wx-token').text('Hide');
            } else {
                showMsg(decodeHtmlEntities((data && data.error) || 'Token not found; start the daemon once.'), 'danger');
            }
        });
    });

    $('#btn-wx-copy-token').click(function () {
        var val = $('#wx-token').val();
        if (val) {
            copyText(val, 'API token copied.');
            return;
        }
        ajaxGet('/api/wechatbridge/service/token', {}, function (data) {
            if (data && data.ok && data.token) {
                var tok = decodeHtmlEntities(data.token);
                $('#wx-token').val(tok);
                copyText(tok, 'API token copied.');
            } else {
                showMsg(decodeHtmlEntities((data && data.error) || 'Token not found; start the daemon once.'), 'danger');
            }
        });
    });

    function sendQuickText() {
        var to = ($('#wx-send-to').val() || '').trim();
        var text = $('#wx-send-text').val();
        if (!to || !text) { showMsg('Recipient and message are required.', 'warning'); return; }
        ajaxCall('/api/wechatbridge/service/sendText', { to: to, text: text }, function (data) {
            if (data && data.ok === false) { showMsg(decodeHtmlEntities(data.error) || 'Send failed.', 'danger'); return; }
            showMsg('Message sent (' + (data && data.message_id ? data.message_id : 'ok') + ').', 'success');
            $('#wx-send-text').val('');
        });
    }
    $('#btn-wx-send').click(sendQuickText);
    $('#wx-send-text').on('keypress', function (e) {
        if (e.which === 13) { e.preventDefault(); sendQuickText(); }
    });

    $('#btn-wx-pull').click(function () {
        var to = ($('#wx-pull-to').val() || '').trim();
        if (!to) { showMsg('Recipient is required.', 'warning'); return; }
        ajaxCall('/api/wechatbridge/service/pull', { to: to }, function (data) {
            if (data && data.ok === false) { showMsg(decodeHtmlEntities(data.error) || 'Pull failed.', 'danger'); return; }
            showMsg('Buffered messages flushed' + (data && data.flushed != null ? ' (' + data.flushed + ')' : '') + '.', 'success');
        });
    });

    function sendNotifyText() {
        var text = $('#wx-notify-text').val();
        if (!text) { showMsg('Notification text is required.', 'warning'); return; }
        ajaxCall('/api/wechatbridge/service/notify', { text: text }, function (data) {
            if (data && data.ok === false) { showMsg(decodeHtmlEntities(data.error) || 'Notify failed.', 'danger'); return; }
            var target = decodeHtmlEntities(data && data.target ? data.target : '');
            showMsg('Notification sent' + (target ? ' to ' + target : '') + '.', 'success');
            $('#wx-notify-text').val('');
        });
    }
    $('#btn-wx-notify').click(sendNotifyText);
    $('#wx-notify-text').on('keypress', function (e) {
        if (e.which === 13) { e.preventDefault(); sendNotifyText(); }
    });

    $('#btn-wx-webhook-test').click(function () {
        ajaxCall('/api/wechatbridge/service/webhookTest', {}, function (data) {
            var ok = data && data.ok !== false;
            showMsg(ok ? 'Test event dispatched to the webhook URL.' : (decodeHtmlEntities(data && data.error) || 'Dispatch failed.'), ok ? 'success' : 'danger');
        });
    });

    $('a[href="#wx-tab-logs"]').on('shown.bs.tab', loadLogs);
    $('#btn-wx-logs-refresh').click(loadLogs);
    $('#wx-log-lines').change(loadLogs);
    $('#btn-wx-logs-copy').click(function () {
        copyText($('#wx-log-output').text(), 'Logs copied.');
    });
});
</script>

<div class="content-box">
  <div class="content-box-main">
    <div class="wx-header">
      <div class="wx-title-wrap">
        <h3 class="wx-title"><i class="fa fa-comments"></i> {{ lang._('WeChat Bridge') }}</h3>
        <span id="wx-status-pill"><span class="wx-badge wx-badge-muted"><span class="wx-dot muted"></span>{{ lang._('Checking…') }}</span></span>
        <span id="wx-version-pill" class="wx-badge wx-badge-info">v—</span>
        <span id="wx-port-chip" class="wx-chip">:{{ listenPort|default('9511') }}</span>
      </div>
      <div class="wx-actions">
        <button id="btn-wx-start" class="btn btn-success btn-sm"><i class="fa fa-play"></i> {{ lang._('Start') }}</button>
        <button id="btn-wx-restart" class="btn btn-warning btn-sm"><i class="fa fa-refresh"></i> {{ lang._('Restart') }}</button>
        <button id="btn-wx-stop" class="btn btn-danger btn-sm"><i class="fa fa-stop"></i> {{ lang._('Stop') }}</button>
        <button id="btn-wx-logout" class="btn btn-danger btn-sm" disabled><i class="fa fa-unlink"></i> {{ lang._('Unlink') }}</button>
        <button id="btn-wx-refresh" class="btn btn-default btn-sm"><i class="fa fa-sync"></i> {{ lang._('Refresh') }}</button>
      </div>
    </div>

    <div id="wx-action-msg" class="alert alert-info" style="display:none;"></div>

    <div id="wx-lasterror" class="wx-alert-banner" style="display:none;" role="alert">
      <div class="wx-alert-body">
        <i class="fa fa-exclamation-triangle"></i>
        <span id="wx-lasterror-text"></span>
      </div>
      <button id="btn-wx-relink" class="btn btn-danger btn-xs" style="display:none;"><i class="fa fa-qrcode"></i> {{ lang._('Re-link via QR') }}</button>
    </div>

    <div class="wx-cards" id="wx-cards">
      <div class="wx-card">
        <div class="wx-card-label"><i class="fa fa-wechat"></i> {{ lang._('Bridge & Account') }}</div>
        <div class="wx-card-value" id="wx-status">—</div>
        <div class="wx-card-sub">{{ lang._('Acct:') }} <span id="wx-account" class="wx-mono">—</span> · {{ lang._('UID:') }} <span id="wx-user" class="wx-mono">—</span></div>
      </div>
      <div class="wx-card">
        <div class="wx-card-label"><i class="fa fa-heartbeat"></i> {{ lang._('Polling & Uptime') }}</div>
        <div class="wx-card-value" id="wx-poll-state">—</div>
        <div class="wx-card-sub">{{ lang._('Last poll:') }} <span id="wx-lastpoll">—</span> · {{ lang._('Uptime:') }} <span id="wx-uptime">—</span></div>
      </div>
      <div class="wx-card">
        <div class="wx-card-label"><i class="fa fa-address-book"></i> {{ lang._('Contacts & Queue') }}</div>
        <div class="wx-card-value" id="wx-contacts">—</div>
        <div class="wx-card-sub"><span id="wx-pending">—</span> {{ lang._('buffered outbound') }}</div>
      </div>
      <div class="wx-card">
        <div class="wx-card-label"><i class="fa fa-plug"></i> {{ lang._('API Endpoint') }}</div>
        <div class="wx-card-value wx-mono" id="wx-api-url" style="font-size:15px; line-height:1.6;">:{{ listenPort|default('9511') }}</div>
        <div class="wx-card-sub">REST · SSE · MCP · {{ lang._('Session') }} <span id="wx-session-age">—</span></div>
      </div>
    </div>

    <ul class="nav nav-tabs" role="tablist">
      <li class="active"><a id="tab-overview-link" href="#wx-tab-overview" role="tab" data-toggle="tab"><i class="fa fa-dashboard"></i> {{ lang._('Overview') }}</a></li>
      <li><a id="tab-settings-link" href="#wx-tab-settings" role="tab" data-toggle="tab"><i class="fa fa-cog"></i> {{ lang._('Settings') }}</a></li>
      <li><a id="tab-logs-link" href="#wx-tab-logs" role="tab" data-toggle="tab"><i class="fa fa-file-text-o"></i> {{ lang._('Logs') }}</a></li>
    </ul>

    <div class="tab-content" style="padding-top:16px;">
      <!-- ============ Overview ============ -->
      <div id="wx-tab-overview" class="tab-pane fade in active">
        <div id="wx-pair-section" class="wx-connect-card">
          <div class="wx-section-hdr">
            <h4><i class="fa fa-qrcode"></i> {{ lang._('Link WeChat Account (iLink QR)') }}</h4>
            <span id="wx-qr-exp" class="wx-badge wx-badge-info" style="display:none;"></span>
          </div>
          <div class="wx-pair-grid">
            <div class="wx-qr-stage">
              <div class="wx-qr-frame">
                <div id="wx-qr-idle" class="wx-qr-placeholder">
                  <i class="fa fa-qrcode"></i>
                  <span>{{ lang._('Click "Generate QR Code" to start pairing.') }}</span>
                </div>
                <div id="wx-qr-generating" class="wx-qr-placeholder" style="display:none;">
                  <i class="fa fa-spinner fa-spin"></i>
                  <span>{{ lang._('Contacting Tencent iLink…') }}</span>
                </div>
                <div id="wx-qr-panel" style="display:none;">
                  <div id="wx-qr-box"></div>
                </div>
              </div>
              <div id="wx-qr-state" class="wx-hint" style="text-align:center; min-height:18px;"></div>
            </div>

            <div>
              <ol class="wx-steps">
                <li>{{ lang._('Open WeChat on your phone and tap the top-right + → Scan.') }}</li>
                <li>{{ lang._('Scan the QR code on the left (codes auto-refresh if needed).') }}</li>
                <li>{{ lang._('Confirm login on your phone; enter the PIN below if prompted.') }}</li>
              </ol>
              <div class="wx-pair-actions">
                <button id="btn-wx-qr" class="btn btn-primary"><i class="fa fa-qrcode"></i> {{ lang._('Generate QR Code') }}</button>
                <button id="btn-wx-copy-qr-url" class="btn btn-default btn-sm" style="display:none;"><i class="fa fa-link"></i> {{ lang._('Copy QR URL') }}</button>
              </div>
              <div id="wx-verify-panel" style="display:none; max-width:360px; margin-top:12px;">
                <label class="wx-hint" for="wx-verify-code" style="display:block; margin-bottom:6px; font-weight:600; opacity:0.9;">
                  {{ lang._('Verification Code') }}
                </label>
                <div class="input-group">
                  <input id="wx-verify-code" type="text" class="form-control" placeholder="123456" autocomplete="one-time-code" />
                  <span class="input-group-btn">
                    <button id="btn-wx-verify" class="btn btn-primary">{{ lang._('Verify') }}</button>
                  </span>
                </div>
              </div>
            </div>
          </div>
        </div>

        <div id="wx-send-section" style="display:none;">
          <div class="wx-two-col">
            <div class="wx-section-card">
              <div class="wx-section-hdr">
                <h4><i class="fa fa-paper-plane"></i> {{ lang._('Send Message & Alert') }}</h4>
              </div>
              <div class="wx-field-stack">
                <div class="input-group">
                  <span class="input-group-addon">{{ lang._('To') }}</span>
                  <input id="wx-send-to" type="text" class="form-control" placeholder="{{ lang._('User ID or remark (no spaces)') }}" />
                </div>
                <div class="input-group">
                  <span class="input-group-addon">{{ lang._('Text') }}</span>
                  <input id="wx-send-text" type="text" class="form-control" placeholder="{{ lang._('Test message from your router') }}" />
                  <span class="input-group-btn">
                    <button id="btn-wx-send" class="btn btn-primary"><i class="fa fa-paper-plane"></i> {{ lang._('Send') }}</button>
                  </span>
                </div>
                <div class="input-group">
                  <span class="input-group-addon">{{ lang._('Notify') }}</span>
                  <input id="wx-notify-text" type="text" class="form-control" placeholder="{{ lang._('Alert to Notify Target (default filehelper)') }}" />
                  <span class="input-group-btn">
                    <button id="btn-wx-notify" class="btn btn-default">{{ lang._('Notify') }}</button>
                  </span>
                </div>
              </div>
              <p class="wx-hint">
                {{ lang._('Cron / CLI: System → Settings → Cron → /usr/local/sbin/configctl with parameters wechatbridge notify "health ping".') }}
              </p>
            </div>

            <div class="wx-section-card">
              <div class="wx-section-hdr">
                <h4><i class="fa fa-inbox"></i> {{ lang._('Buffered Outbound Queue') }}</h4>
              </div>
              <div class="input-group">
                <span class="input-group-addon">{{ lang._('Flush for') }}</span>
                <input id="wx-pull-to" type="text" class="form-control" placeholder="{{ lang._('User ID or remark (no spaces)') }}" />
                <span class="input-group-btn">
                  <button id="btn-wx-pull" class="btn btn-default" title="{{ lang._('Deliver messages buffered by the 10-message limit') }}">{{ lang._('Pull') }}</button>
                </span>
              </div>
              <p class="wx-hint" style="margin-top:10px;">
                {{ lang._('iLink caps unsolicited outbound messages per contact until the recipient replies. Buffered messages flush automatically on reply when Auto Flush is enabled, or manually here.') }}
              </p>
              <p class="wx-hint">
                {{ lang._('Recipients passed through configd must be 1–128 chars of [A-Za-z0-9_@.:-] (no spaces). Message text is base64-encoded end to end.') }}
              </p>
            </div>
          </div>
        </div>

        <div class="wx-section-card">
          <div class="wx-section-hdr">
            <h4><i class="fa fa-key"></i> {{ lang._('API Token & Webhook') }}</h4>
            <button id="btn-wx-webhook-test" class="btn btn-default btn-xs"><i class="fa fa-bolt"></i> {{ lang._('Test Webhook') }}</button>
          </div>
          <div class="wx-two-col" style="margin-bottom:0;">
            <div>
              <p class="wx-hint" style="margin-top:0; margin-bottom:8px;">
                {{ lang._('Bearer token for REST, SSE, and iLink facade endpoints on the router.') }}
              </p>
              <div class="input-group">
                <input id="wx-token" type="password" class="form-control wx-mono" readonly placeholder="••••••••" />
                <span class="input-group-btn">
                  <button id="btn-wx-token" class="btn btn-default">{{ lang._('Show') }}</button>
                  <button id="btn-wx-copy-token" class="btn btn-default" title="{{ lang._('Copy') }}"><i class="fa fa-copy"></i></button>
                </span>
              </div>
            </div>
            <div>
              <div class="wx-endpoint-list" style="margin-top:0;">
                <div class="wx-endpoint-row"><span class="wx-method">GET</span><span class="wx-mono">/api/v1/status</span></div>
                <div class="wx-endpoint-row"><span class="wx-method">POST</span><span class="wx-mono">/api/v1/send</span></div>
                <div class="wx-endpoint-row"><span class="wx-method">GET</span><span class="wx-mono">/api/v1/events</span></div>
              </div>
            </div>
          </div>
        </div>
      </div>

      <!-- ============ Settings ============ -->
      <div id="wx-tab-settings" class="tab-pane fade">
        {{ partial("layout_partials/base_form",['fields':generalForm,'id':'frm_general_settings']) }}
        <div class="wx-save-bar">
          <button id="btn-wx-save" class="btn btn-primary"><i class="fa fa-save"></i> {{ lang._('Save & Apply') }}</button>
        </div>
      </div>

      <!-- ============ Logs ============ -->
      <div id="wx-tab-logs" class="tab-pane fade">
        <div class="wx-toolbar">
          <select id="wx-log-lines" class="form-control" style="width:auto;">
            <option value="100">100 {{ lang._('lines') }}</option>
            <option value="250">250 {{ lang._('lines') }}</option>
            <option value="500">500 {{ lang._('lines') }}</option>
          </select>
          <button id="btn-wx-logs-refresh" class="btn btn-default btn-sm"><i class="fa fa-refresh"></i> {{ lang._('Refresh') }}</button>
          <button id="btn-wx-logs-copy" class="btn btn-default btn-sm"><i class="fa fa-copy"></i> {{ lang._('Copy') }}</button>
          <label style="margin:0 0 0 8px; font-weight:500; font-size:12.5px; cursor:pointer; display:inline-flex; align-items:center; gap:5px;">
            <input id="wx-logs-auto" type="checkbox" style="margin:0;" /> {{ lang._('Auto-refresh (5s)') }}
          </label>
        </div>
        <pre id="wx-log-output" class="wx-log">{{ lang._('Loading...') }}</pre>
      </div>
    </div>
  </div>
</div>
