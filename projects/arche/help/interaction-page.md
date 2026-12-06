interaction-page

  定位：
    用户在同一个任务上下文里持续停留的界面。一个页面围绕一个用户任务或稳定的
    工作上下文，不按数据库表、代码模块或接口划分。

  字段：
    公共字段 --name / --parent / --position / --note / --display-name 与公共写法见 `arche help interaction`。
    --display-name   页面控件名称，必填；如“任务列表页面”
    --position       一句话说明页面让用户完成什么任务，必填（`arche check interaction`
                     要求非空）

  宿主：
    InteractionSystem，且该系统必须是 medium = ui：ui 系统的 top_level 只允许 page 与
    dialog，在 medium = cli 的系统下建 page 会被 `arche check interaction` 判为
    「与 medium 不匹配」。page 是顶层对象，自动进入系统 top_level。

  写法：
    - children 只放基础对象和 panel；command、mode 不能成为 page 的子对象；menu、
      notification、tooltip 用 `--parent <page>` 挂在页面下，但各自有独立的类型段，
      不进入 children 列表。
    - 不设 route、users、states、layout、operations。

  创建：
    arche create interaction-page --parent interaction/system/<system> \
      --name <name> --display-name <控件名称> --position <一句话作用>

  更新：
    # --note 是整表替换：这里给出的备注就是全部备注，旧备注不会保留，
    # 要保留就必须全部重写。
    arche update <page> --display-name <控件名称> --position <一句话作用> --note <说明>

