<?php
// PHPDevo 测试夹具：Webman 服务配置（监听端口 8787，兼容 env 回退写法）
return [
    'listen' => env('SERVER_LISTEN', 'http://0.0.0.0:8787'),
    'transport' => 'tcp',
    'context' => [],
    'name' => 'webman',
    'count' => 1,
];
