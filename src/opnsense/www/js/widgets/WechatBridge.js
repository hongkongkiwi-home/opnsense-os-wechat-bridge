/*
 * OPNsense Dashboard Widget for os-wechat-bridge
 *
 * Status dot: green = linked and last iLink poll ≤ 2 min, amber ≤ 30 min,
 * red otherwise (or not linked). Account, contacts, pending-queue depth and
 * session age round it off; click-through lives in the Metadata link.
 */

const esc = (v) => $('<div>').text(v == null ? '' : String(v)).html();

const injectStyles = () => {
    if (document.getElementById('wx-widget-styles')) return;
    const style = document.createElement('style');
    style.id = 'wx-widget-styles';
    style.textContent = `
        .wx-w-root { container-type: inline-size; min-width: 0; overflow: hidden; padding: 10px 12px 12px; display: flex; flex-direction: column; gap: 10px; font-variant-numeric: tabular-nums; }
        .wx-w-top { display: flex; align-items: center; justify-content: space-between; flex-wrap: wrap; gap: 8px; }
        .wx-w-pill { display: inline-flex; align-items: center; gap: 5px; padding: 3px 9px; border-radius: 999px; font-size: 11.5px; font-weight: 600; line-height: 1.3; white-space: nowrap; }
        .wx-w-pill.ok { background: rgba(34, 197, 94, 0.16); color: #22c55e; border: 1px solid rgba(34, 197, 94, 0.38); }
        .wx-w-pill.warn { background: rgba(245, 158, 11, 0.16); color: #f59e0b; border: 1px solid rgba(245, 158, 11, 0.40); }
        .wx-w-pill.err { background: rgba(239, 68, 68, 0.16); color: #ef4444; border: 1px solid rgba(239, 68, 68, 0.40); }
        .wx-w-pill.muted { background: rgba(148, 163, 184, 0.12); color: #9ca3af; border: 1px solid rgba(148, 163, 184, 0.28); }
        .wx-w-dot { width: 7px; height: 7px; border-radius: 50%; flex-shrink: 0; background: currentColor; }
        .wx-w-dot.glow { box-shadow: 0 0 0 3px rgba(34, 197, 94, 0.22); }
        .wx-w-dot.warn.glow { box-shadow: 0 0 0 3px rgba(245, 158, 11, 0.24); }
        .wx-w-meta { display: grid; grid-template-columns: repeat(auto-fit, minmax(110px, 1fr)); gap: 8px; padding-top: 8px; border-top: 1px solid rgba(148, 163, 184, 0.18); }
        .wx-w-meta-item { display: flex; flex-direction: column; gap: 3px; min-width: 0; }
        .wx-w-meta-label { font-size: 10.5px; font-weight: 700; text-transform: uppercase; letter-spacing: 0.05em; opacity: 0.65; }
        .wx-w-meta-val { font-size: 12px; font-weight: 600; line-height: 1.35; overflow-wrap: anywhere; word-break: normal; }
        .wx-w-hint { font-size: 11px; opacity: 0.75; line-height: 1.4; }
        .wx-w-alert { display: flex; align-items: flex-start; gap: 6px; padding: 7px 9px; border-radius: 6px; background: rgba(239, 68, 68, 0.12); border: 1px solid rgba(239, 68, 68, 0.35); color: #ef4444; font-size: 11.5px; font-weight: 600; line-height: 1.4; overflow-wrap: anywhere; }
        .wx-w-alert .wx-w-alert-body { display: flex; flex-direction: column; gap: 2px; min-width: 0; }
        .wx-w-alert .wx-w-alert-hint { font-weight: 500; opacity: 0.85; }
        .wx-w-empty { text-align: center; padding: 14px 10px; opacity: 0.75; font-size: 12.5px; }
    `;
    document.head.appendChild(style);
};

const humanAge = (secs) => {
    if (secs == null) return '—';
    if (secs < 60) return Math.round(secs) + 's';
    if (secs < 3600) return Math.round(secs / 60) + 'm';
    if (secs < 86400) return Math.round(secs / 3600) + 'h';
    return Math.round(secs / 86400) + 'd';
};

export default class WechatBridge extends BaseTableWidget {
    constructor() {
        super();
        this.tickTimeout = 15;
        this._lastData = null;
        this._retryCount = 0;
    }

    getGridOptions() {
        return {
            minW: 4,
            sizeToContent: 300
        };
    }

    getMarkup() {
        injectStyles();
        const $container = $('<div class="wx-w-root" id="wechatbridge-widget-body"></div>');
        $container.html('<div class="wx-w-empty">Loading...</div>');
        return $container;
    }

    async onWidgetTick() {
        const $root = $('#wechatbridge-widget-body');
        let data = null;
        try {
            data = await this.ajaxCall('/api/wechatbridge/service/status');
        } catch (_e) {
            data = null;
        }
        if (!data || !data.ok) {
            if (this._lastData) return;
            if (!this._retryCount) {
                this._retryCount = 1;
                setTimeout(() => { this.onWidgetTick(); }, 800);
                return;
            }
            $root.html(`<div class="wx-w-empty"><span class="wx-w-pill muted"><span class="wx-w-dot"></span>${esc(this.translations.unavailable || 'Unavailable')}</span></div>`);
            return;
        }
        this._retryCount = 0;
        this._lastData = data;

        const t = this.translations || {};
        const loggedIn = !!data.logged_in;
        const lastError = data.last_error || null;
        const expired = !!(lastError && /session expired/i.test(lastError));
        const pollAge = data.last_poll_at != null ? Math.max(0, Date.now() / 1000 - data.last_poll_at) : null;
        let cls = 'err';
        let text = t.not_linked || 'Not linked';
        let dot = 'wx-w-dot err glow';
        if (expired) {
            // Session alert (daemon session_expired): the bot needs a re-link.
            cls = 'err';
            text = t.session_expired || 'Session expired';
            dot = 'wx-w-dot err glow';
        } else if (loggedIn && pollAge != null && pollAge <= 120) {
            cls = 'ok';
            text = t.connected || 'Connected';
            dot = 'wx-w-dot glow';
        } else if (loggedIn && (pollAge == null || pollAge <= 1800)) {
            cls = 'warn';
            text = pollAge == null ? (t.awaiting || 'Awaiting first poll') : (t.stale || 'Stale poll');
            dot = 'wx-w-dot warn glow';
        } else if (loggedIn) {
            text = t.no_polls || 'No recent polls';
        }

        const meta = (label, val) => `
            <div class="wx-w-meta-item">
                <span class="wx-w-meta-label">${esc(label)}</span>
                <span class="wx-w-meta-val">${val}</span>
            </div>`;

        const sessionAge = data.session_age_s != null ? humanAge(data.session_age_s) : '—';
        const aging = loggedIn && data.session_age_s != null && data.session_age_s >= 14 * 86400;

        $root.html(`
            <div class="wx-w-top">
                <span class="wx-w-pill ${cls}"><span class="${dot}"></span>${esc(text)}</span>
                <span class="wx-w-pill muted">v${esc(data.version || '?')}</span>
            </div>
            ${lastError ? `
            <div class="wx-w-alert" role="alert">
                <span aria-hidden="true">!</span>
                <span class="wx-w-alert-body">
                    <span>${esc(lastError)}</span>
                    ${expired ? `<span class="wx-w-alert-hint">${esc(t.rescan_now || 'Re-link via Services → WeChat Bridge → QR login.')}</span>` : ''}
                </span>
            </div>` : ''}
            <div class="wx-w-meta">
                ${meta(t.account || 'Account', esc(data.account_id || '—'))}
                ${meta(t.contacts || 'Contacts', esc(data.contacts != null ? data.contacts : '—'))}
                ${meta(t.pending || 'Pending', esc(data.pending_total != null ? data.pending_total : '—'))}
                ${meta(t.session || 'Session', esc(sessionAge))}
            </div>
            ${aging ? `<div class="wx-w-hint">${esc(t.rescan_hint || 'Session is aging — re-link via Services → WeChat Bridge if sends start failing.')}</div>` : ''}
        `);
    }
}
