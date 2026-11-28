interaction-password-input

  定位：
    密码输入。

  字段：
    --label          字段标签，必填
    --placeholder    空值提示，可选
    --required       是否必填；不填默认 false
    --validation     长度或复杂度要求
    --position       一句话说明字段让用户填写什么
    --note           特殊状态说明

  宿主：
    page、panel、dialog 或 menu。

  写法：
    - 不写 default；不写实际密码或掩码字符。

  创建：
    arche create interaction-password-input --parent <宿主> --name <name> \
      --position <一句话作用> --label "密码" --required true \
      --validation "至少 8 个字符，包含字母和数字。"

  更新：
    arche update <password-input> --validation <规则>

