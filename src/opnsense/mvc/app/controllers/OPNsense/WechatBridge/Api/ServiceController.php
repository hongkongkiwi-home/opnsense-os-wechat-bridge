<?php

namespace OPNsense\WechatBridge\Api;

use OPNsense\Base\ApiControllerBase;
use OPNsense\Core\Backend;

class ServiceController extends ApiControllerBase
{
    /**
     * Run a configd action and decode its ONE JSON line (printed by
     * `wechatbridge-daemon ctl …`). Non-JSON output still surfaces.
     */
    private function runJsonAction(string $action, array $params = []): array
    {
        $backend = new Backend();
        $raw = trim((string)$backend->configdpRun('wechatbridge ' . $action, $params));
        $decoded = json_decode($raw, true);
        if (!is_array($decoded)) {
            return ['ok' => false, 'raw' => $raw];
        }
        // OPNsense Response::send() HTML-escapes browser JSON responses
        // (`htmlspecialchars(..., ENT_NOQUOTES)`), which breaks `<svg>` tags;
        // surface base64 alongside raw SVG so browsers decode cleanly.
        if (isset($decoded['qrcode_svg']) && is_string($decoded['qrcode_svg']) && $decoded['qrcode_svg'] !== '') {
            $decoded['qrcode_svg_b64'] = base64_encode($decoded['qrcode_svg']);
        }
        return $decoded;
    }

    /**
     * rc.d service commands emit no output; the UI reflects the real state
     * through the polled status action.
     */
    private function runServiceAction(string $cmd): array
    {
        $backend = new Backend();
        $backend->configdpRun('wechatbridge ' . $cmd, []);
        return ['ok' => true, 'action' => $cmd];
    }

    /**
     * Params that still ride configd `%s` interpolation (root sh) are safe
     * only with this strict charset. Contact display names with spaces do
     * NOT qualify here — address them by user ID (free text goes through
     * --text-b64 instead, never through the shell).
     */
    private static function safeParam(string $value): bool
    {
        return preg_match('/^[A-Za-z0-9_@.:\-]{1,128}$/', $value) === 1;
    }

    public function toolsAction(): array
    {
        if (!$this->request->isPost()) {
            return ['ok' => false, 'error' => 'POST required'];
        }
        $operation = (string)$this->request->getPost('operation', 'string', '');
        $payload = (string)$this->request->getPost('payload', null, '{}');
        if (!preg_match('/^[a-z-]{1,32}$/D', $operation) || strlen($payload) > 16384 ||
            !is_object(json_decode($payload))) {
            return ['ok' => false, 'error' => 'Invalid tool request'];
        }
        return $this->runJsonAction('tools', [$operation, base64_encode($payload)]);
    }

    public function reconfigureAction(): array
    {
        if (!$this->request->isPost()) {
            return ['ok' => false, 'error' => 'POST required'];
        }
        return $this->runJsonAction('reconfigure');
    }

    public function startAction(): array
    {
        if (!$this->request->isPost()) {
            return ['ok' => false, 'error' => 'POST required'];
        }
        return $this->runServiceAction('start');
    }

    public function stopAction(): array
    {
        if (!$this->request->isPost()) {
            return ['ok' => false, 'error' => 'POST required'];
        }
        return $this->runServiceAction('stop');
    }

    public function restartAction(): array
    {
        if (!$this->request->isPost()) {
            return ['ok' => false, 'error' => 'POST required'];
        }
        return $this->runServiceAction('restart');
    }

    public function statusAction(): array
    {
        return $this->runJsonAction('status');
    }

    /**
     * §Phase 7: switch the implicit (default) identity. account_id matches
     * the same safe charset as login_id (ilink user ids carry `@`).
     */
    public function accountDefaultAction(): array
    {
        if (!$this->request->isPost()) {
            return ['ok' => false, 'error' => 'POST required'];
        }
        $accountId = (string)$this->request->getPost('account_id', 'string', '');
        if ($accountId === '') {
            return ['ok' => false, 'error' => 'account_id is required'];
        }
        if (!self::safeParam($accountId)) {
            return ['ok' => false, 'error' => 'account_id must match [A-Za-z0-9_@.:-]{1,128}'];
        }
        return $this->runJsonAction('account-default', [$accountId]);
    }

    /**
     * §Phase 7: stop and forget one identity (stores stay for re-login).
     */
    public function accountRemoveAction(): array
    {
        if (!$this->request->isPost()) {
            return ['ok' => false, 'error' => 'POST required'];
        }
        $accountId = (string)$this->request->getPost('account_id', 'string', '');
        if ($accountId === '') {
            return ['ok' => false, 'error' => 'account_id is required'];
        }
        if (!self::safeParam($accountId)) {
            return ['ok' => false, 'error' => 'account_id must match [A-Za-z0-9_@.:-]{1,128}'];
        }
        return $this->runJsonAction('account-remove', [$accountId]);
    }

    public function tokenAction(): array
    {
        return $this->runJsonAction('token');
    }

    public function qrAction(): array
    {
        return $this->runJsonAction('qr');
    }

    public function qrStatusAction(): array
    {
        $loginId = (string)$this->request->get('login_id', 'string', '');
        if ($loginId === '') {
            return ['ok' => false, 'error' => 'login_id is required'];
        }
        if (!self::safeParam($loginId)) {
            return ['ok' => false, 'error' => 'login_id must match [A-Za-z0-9_@.:-]{1,128}'];
        }
        return $this->runJsonAction('qrstatus', [$loginId]);
    }

    public function qrVerifyAction(): array
    {
        if (!$this->request->isPost()) {
            return ['ok' => false, 'error' => 'POST required'];
        }
        $loginId = (string)$this->request->getPost('login_id', 'string', '');
        $code = (string)$this->request->getPost('code', 'string', '');
        if ($loginId === '' || $code === '') {
            return ['ok' => false, 'error' => 'login_id and code are required'];
        }
        foreach (['login_id' => $loginId, 'code' => $code] as $name => $value) {
            if (!self::safeParam($value)) {
                return ['ok' => false, 'error' => "{$name} must match [A-Za-z0-9_@.:-]{1,128}"];
            }
        }
        return $this->runJsonAction('qrverify', [$loginId, $code]);
    }

    public function logoutAction(): array
    {
        if (!$this->request->isPost()) {
            return ['ok' => false, 'error' => 'POST required'];
        }
        return $this->runJsonAction('logout');
    }

    public function pullAction(): array
    {
        if (!$this->request->isPost()) {
            return ['ok' => false, 'error' => 'POST required'];
        }
        $to = (string)$this->request->getPost('to', 'string', '');
        if ($to === '') {
            return ['ok' => false, 'error' => 'to is required'];
        }
        if (!self::safeParam($to)) {
            return ['ok' => false, 'error' => 'to must match [A-Za-z0-9_@.:-]{1,128} (use the user ID — display names with spaces are not valid here)'];
        }
        return $this->runJsonAction('pull', [$to]);
    }

    public function sendTextAction(): array
    {
        if (!$this->request->isPost()) {
            return ['ok' => false, 'error' => 'POST required'];
        }
        $to = (string)$this->request->getPost('to', 'string', '');
        $text = (string)$this->request->getPost('text', 'string', '');
        if ($to === '' || $text === '') {
            return ['ok' => false, 'error' => 'to and text are required'];
        }
        if (!self::safeParam($to)) {
            return ['ok' => false, 'error' => 'to must match [A-Za-z0-9_@.:-]{1,128} (use the user ID — display names with spaces are not valid here)'];
        }
        // Free text must never ride configd's `%s` (configd runs root sh):
        // base64 it and let the daemon decode --text-b64.
        return $this->runJsonAction('sendtext', [$to, base64_encode($text)]);
    }

    public function webhookTestAction(): array
    {
        if (!$this->request->isPost()) {
            return ['ok' => false, 'error' => 'POST required'];
        }
        return $this->runJsonAction('webhooktest');
    }

    public function notifyAction(): array
    {
        if (!$this->request->isPost()) {
            return ['ok' => false, 'error' => 'POST required'];
        }
        $text = (string)$this->request->getPost('text', 'string', '');
        if ($text === '') {
            return ['ok' => false, 'error' => 'text is required'];
        }
        // base64: free text never passes through the configd `%s` shell.
        return $this->runJsonAction('notify', [base64_encode($text)]);
    }

    public function logsAction(): array
    {
        $lines = (int)$this->request->get('lines', 'int', 150);
        if ($lines < 10) {
            $lines = 10;
        } elseif ($lines > 500) {
            $lines = 500;
        }
        $backend = new Backend();
        $raw = (string)$backend->configdpRun('wechatbridge logs', [(string)$lines]);
        return ['ok' => true, 'lines' => $raw];
    }
}
