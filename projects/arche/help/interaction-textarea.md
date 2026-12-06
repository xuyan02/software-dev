interaction-textarea

  定位：
    多行文本输入。

  字段：
    公共字段 --name / --parent / --position / --note / --display-name 与公共写法见 `arche help interaction`。
    --label          字段标签，必填
    --placeholder    空值提示，可选
    --required       是否必填；省略时记录里是 `null`，不是 false；要表达 false 必须写 `--required false`
    --default        固定设计默认值
    --rows           可见行数；省略时记录里是 `null`，不是 3；要固定行数必须写出
    --validation     长度限制和错误提示

  宿主：
    page、panel、dialog 或 menu。

  写法：
    - 长文本、说明、评论用 textarea；短文本用 text-input。
    - 不写实际评论内容。

  创建：
    arche create interaction-textarea --parent <宿主> --name <name> \
      --display-name "取消原因多行输入框" \
      --position <一句话作用> --label "取消原因" --rows 4 --required true

  更新：
    arche update <textarea> --rows 6

