<?php

namespace OPNsense\WechatBridge;

use OPNsense\Base\IndexController as BaseIndexController;

class IndexController extends BaseIndexController
{
    public function indexAction()
    {
        $model = new \OPNsense\WechatBridge\General();
        $this->view->generalForm = $this->getForm('general');
        $this->view->listenPort = (string)$model->general->listen_port;
    }
}
