interaction-textarea

  定位：
    多行文本输入。

  字段：
    --display-name   控件名称，必填；格式：业务限定+控件类型
    --label          字段标签，必填
    --placeholder    空值提示，可选
    --required       是否必填；省略时记录里是 `null`（没有消费者把 null 当 false）
    --default        固定设计默认值
    --rows           可见行数；省略时记录里是 `null`（没有默认 3，也没有消费者把 null 当 3）
    --validation     长度限制和错误提示
    --position       一句话说明字段让用户填写什么，必填（`arche check interaction` 要求非空）
    --note           特殊状态说明

  宿主：
    page、panel、dialog 或 menu。

  写法：
    - display_name 写控件名称（业务限定 + 控件类型），不能用控件文案代替。
    - 长文本、说明、评论用 textarea；短文本用 text-input。
    - 不写实际评论内容。

  创建：
    arche create interaction-textarea --parent <宿主> --name <name> \
      --display-name "取消原因多行输入框" \
      --position <一句话作用> --label "取消原因" --rows 4 --required true

  更新：
    arche update <textarea> --rows 6

