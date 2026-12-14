<?php

namespace OPNsense\WechatBridge\Api;

use OPNsense\Base\ApiControllerBase;
use OPNsense\Core\Config;

class GeneralController extends ApiControllerBase
{
    public function getAction()
    {
        $result = [];
        $model = new \OPNsense\WechatBridge\General();
        $result['general'] = $model->getNodes();
        return $result;
    }

    public function setAction()
    {
        if (!$this->request->isPost()) {
            return ['result' => 'error', 'error' => 'POST required'];
        }
        $model = new \OPNsense\WechatBridge\General();
        $data = $this->request->getPost('wechatbridge', null, null);
        if ($data === null || !is_array($data)) {
            return ['result' => 'error', 'error' => 'missing wechatbridge payload'];
        }
        $model->setNodes($data);
        $validation = $model->validate();
        if (!empty($validation)) {
            return ['result' => 'error', 'validations' => $validation];
        }
        $model->serializeToConfig();
        Config::getInstance()->save();
        return ['result' => 'saved'];
    }
}
