interaction-image

  定位：
    图片占位。

  字段：
    公共字段 --name / --parent / --position / --note / --display-name 与公共写法见 `arche help interaction`。
    --position   说明显示什么图片，必填
    --note       替代文本和没有图片时的回退

  宿主：
    page、panel、dialog、menu、notification 或 tooltip。

  写法：
    - 不写 source、URL、alt 字段；地址在设计阶段不可知。
    - 替代文本写在 `--note`，例如“替代文本：项目封面图。”；没有图片时的回退另写
      一条 `--note`。不写 `{...}` 这类运行时占位符，也不叠用两层冒号。

  创建：
    arche create interaction-image --parent <宿主> --name <name> \
      --display-name "项目封面图片" \
      --position "显示项目封面图。" --note "替代文本：项目封面图。"

  更新：
    arche update <image> --position <说明> --note <替代文本>

