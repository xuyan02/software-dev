暂存和提交：

  arche status
  arche status --porcelain
  arche status --porcelain --detail
  arche add <qname>...
  arche add -A
  arche add --file <source-path>
  arche add --directory <source-dir>
  arche unstage <qname>...
  arche unstage --file <source-path>
  arche unstage --directory <source-dir>
  arche diff
  arche diff --staged
  arche reset
  arche reset <qname>...
  arche reset --hard
  arche commit -m "message" [--author <name>]
  arche rm <qname>... [--force] [--recursive]

状态：

  HEAD      上次提交
  index     下次提交
  worktree  当前状态

  status 的 Changes to be committed = HEAD ↔ index
  status 的 Changes not staged      = index ↔ worktree

规则：

  对象级暂存，不做字段级暂存；
  commit 只使用 index；
  空提交需要 --allow-empty；
  checkout 有未提交修改时拒绝；丢弃本地改动用 `arche pull --discard` 或
  `arche reset --hard`；
  rm 默认拒绝删除有子对象或仍被引用的对象。
  add --file 按以下关系级联暂存（唯一一份说明，source 页只保留指针），
  分三层：

  对象：
    TechnicalFile，以及 qname 在 `technical/file/<path>/` 下的对象
    TechnicalClass / TechnicalStruct / TechnicalEnum / TechnicalInterface /
    TechnicalFunction / TechnicalMixin（`file` 字段指向被加的文件）
    TechnicalFile 的目录链（technical/file、technical/directory 与各级
    technical/directory/<dir>）

  引用字段：
    上述对象的 source 路径（SourcePath 落在该文件的行范围内）
    它们的 parent 链：沿 parent 引用向上，直到不再有引用本文件子对象的节点

  容器与文档字段对象：
    ObjectList / DocumentList / DocumentParagraphList（包含被引用对象的容器）
    文档字段对象：DocumentText / DocumentList / DocumentTopic / DocumentCode /
    DocumentMermaid / DocumentHtml / DocumentImage；它们被上述对象或容器引用时
    一起暂存

Pack：

  pack 的发布与格式由传输路径决定，规则写在 `arche help remote`（唯一一份说明）；
  本页只说明它对暂存的含义：pack 发布发生在 push/clone/fetch 成功之后，
  与 index/HEAD 无关，`arche commit` 不会改变 pack 的组成。
