interaction-password-input

  定位：
    密码输入。

  字段：
    公共字段 --name / --parent / --position / --note / --display-name 与公共写法见 `arche help interaction`。
    --label          字段标签，必填
    --placeholder    空值提示，可选
    --required       是否必填；省略时记录里是 `null`，不是 false；要表达 false 必须写 `--required false`
    --validation     长度或复杂度要求

  宿主：
    page、panel、dialog 或 menu。

  写法：
    - 不写 default；不写实际密码或掩码字符；口令、密钥、令牌不写进任何字段，见
      `arche help interaction` 的公共写法。

  创建：
    arche create interaction-password-input --parent <宿主> --name <name> \
      --display-name "密码输入框" \
      --position <一句话作用> --label "密码" --required true \
      --validation "至少 8 个字符，包含字母和数字。"

  更新：
    arche update <password-input> --validation <规则>

