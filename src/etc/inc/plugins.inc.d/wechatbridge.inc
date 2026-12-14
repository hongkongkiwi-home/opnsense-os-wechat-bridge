<?php

function wechatbridge_enabled()
{
    $model = new \OPNsense\WechatBridge\General();
    return (string)$model->general->enabled === '1';
}

function wechatbridge_syslog()
{
    return [
        'wechatbridge' => [
            'facility' => ['wechatbridge'],
        ],
    ];
}

function wechatbridge_services()
{
    $services = [];
    $model = new \OPNsense\WechatBridge\General();
    if ((string)$model->general->enabled !== '1') {
        return $services;
    }
    $services[] = [
        'description' => gettext('WeChat iLink bridge daemon'),
        'configd' => [
            'restart' => ['wechatbridge restart'],
            'start' => ['wechatbridge start'],
            'stop' => ['wechatbridge stop'],
        ],
        'name' => 'wechatbridge',
        'pidfile' => '/var/run/wechatbridge.pid',
    ];
    return $services;
}
