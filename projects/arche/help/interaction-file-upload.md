interaction-file-upload

  定位：
    文件上传。

  字段：
    --display-name   控件名称，必填；格式：业务限定+控件类型
    --label       字段标签，必填
    --accept      允许的文件类型；可重复，更新时整表替换（不是追加），要保留的
                  类型必须一起给出
    --max-size    单文件大小上限，字节
    --multiple    是否允许多文件；不填默认 false
    --required    是否必填；省略时记录里是 `null`（没有消费者把 null 当 false）
    --position    一句话说明上传什么文件，必填（`arche check interaction` 要求非空）
    --note        特殊状态说明

  宿主：
    page、panel、dialog 或 menu。

  写法：
    - display_name 写控件名称（业务限定 + 控件类型），不能用控件文案代替。
    - 不写实际上传 URL；写清允许类型。

  创建：
    arche create interaction-file-upload --parent <宿主> --name <name> \
      --display-name "附件上传框" \
      --position <一句话作用> --label "附件" \
      --accept application/pdf --max-size 10485760 --multiple true

  更新：
    # --accept 是整表替换：这一条会把允许类型改成只有 png/jpeg，application/pdf 消失。
    arche update <file-upload> --accept image/png --accept image/jpeg
    # 要保留原有类型就必须一次写全：
    arche update <file-upload> --accept application/pdf --accept image/png \
      --accept image/jpeg

