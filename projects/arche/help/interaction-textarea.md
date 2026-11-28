interaction-textarea

  定位：
    多行文本输入。

  字段：
    --label          字段标签，必填
    --placeholder    空值提示，可选
    --required       是否必填；不填默认 false
    --default        固定设计默认值
    --rows           可见行数；不填默认 3
    --validation     长度限制和错误提示
    --position       一句话说明字段让用户填写什么
    --note           特殊状态说明

  宿主：
    page、panel、dialog 或 menu。

  写法：
    - 长文本、说明、评论用 textarea；短文本用 text-input。
    - 不写实际评论内容。

  创建：
    arche create interaction-textarea --parent <宿主> --name <name> \
      --position <一句话作用> --label "取消原因" --rows 4 --required true

  更新：
    arche update <textarea> --rows 6

