interaction-password-input

  定位：
    密码输入。

  字段：
    --display-name   控件名称，必填；格式：业务限定+控件类型
    --label          字段标签，必填
    --placeholder    空值提示，可选
    --required       是否必填；省略时记录里是 `null`（没有消费者把 null 当 false）
    --validation     长度或复杂度要求
    --position       一句话说明字段让用户填写什么，必填（`arche check interaction` 要求非空）
    --note           特殊状态说明

  宿主：
    page、panel、dialog 或 menu。

  写法：
    - display_name 写控件名称（业务限定 + 控件类型），不能用控件文案代替。
    - 不写 default；不写实际密码或掩码字符；口令、密钥、令牌不写进任何字段，见
      `arche help interaction` 的公共写法。

  创建：
    arche create interaction-password-input --parent <宿主> --name <name> \
      --display-name "密码输入框" \
      --position <一句话作用> --label "密码" --required true \
      --validation "至少 8 个字符，包含字母和数字。"

  更新：
    arche update <password-input> --validation <规则>

