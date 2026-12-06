interaction-file-upload

  定位：
    文件上传。

  字段：
    公共字段 --name / --parent / --position / --note / --display-name 与公共写法见 `arche help interaction`。
    --label       字段标签，必填
    --accept      允许的文件类型；可重复，更新时整表替换（不是追加），要保留的
                  类型必须一起给出
    --max-size    单文件大小上限，字节
    --multiple    是否允许多文件；省略时记录里是 `null`，不是 false；要表达 false 必须写 `--multiple false`
    --required    是否必填；省略时记录里是 `null`，不是 false；要表达 false 必须写 `--required false`

  宿主：
    page、panel、dialog 或 menu。

  写法：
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

