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
        return is_array($decoded) ? $decoded : ['ok' => false, 'raw' => $raw];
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
        return $this->runJsonAction('sendtext', [$to, $text]);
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
        return $this->runJsonAction('notify', [$text]);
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
