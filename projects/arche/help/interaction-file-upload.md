interaction-file-upload

  定位：
    文件上传。

  字段：
    --label       字段标签，必填
    --accept      允许的文件类型；可重复
    --max-size    单文件大小上限，字节
    --multiple    是否允许多文件；不填默认 false
    --required    是否必填；不填默认 false
    --position    一句话说明上传什么文件
    --note        特殊状态说明

  宿主：
    page、panel、dialog 或 menu。

  写法：
    - 不写实际上传 URL；写清允许类型。

  创建：
    arche create interaction-file-upload --parent <宿主> --name <name> \
      --position <一句话作用> --label "附件" \
      --accept application/pdf --max-size 10485760 --multiple true

  更新：
    arche update <file-upload> --accept image/png --accept image/jpeg

