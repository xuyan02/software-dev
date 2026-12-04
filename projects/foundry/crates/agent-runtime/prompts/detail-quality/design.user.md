完成本轮详细设计。

{{design_input}}

本阶段专门要求：

- 按 `arche help design` 和具体对象帮助更新类、接口、函数、数据结构、状态机和错误语义；
- 注意两条检查覆盖的范围：`arche structure check` 只校验归属，`arche check` 不带空间时
  **只校验需求空间**（命令自述「Only the requirement space is checked for now」），所以它们
  都不会发现漏写的详细设计。本阶段的交付判据只能由你自己核对：用 `arche ls` / `arche show`
  逐个确认本范畴内每个类、接口、函数、数据结构都写了详细设计（职责、边界、错误语义、
  关键约束），漏一个就是这一轮没完成。
