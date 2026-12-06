Arche 是版本化的设计仓库。它保存技术、需求和概念设计对象，
以及每个对象上的文档字段。源码只读；设计对象和文档都以内容寻址对象保存。

基本工作流：

  arche init
  arche create ...          创建设计对象
  arche update ...          修改对象字段（参数同 create，文档字段用 --json）
  arche status              查看 worktree/index/HEAD 差异
  arche add ...             暂存
  arche commit -m "..."     提交 index
  arche push                推送到远程

全局参数 `-C, --repo <DIR>` 可以直接对指定目录的仓库执行任意命令，
不需要先 `cd`：

  arche -C /path/to/repo status
  arche --repo /path/to/repo branch list

设计对象不是源码 AST。Arche 不解析源码；TechnicalNamespace、TechnicalClass、
TechnicalMethod 等由使用者根据源码手工创建。source sync 只维护
TechnicalDirectory 和 TechnicalFile。

文档没有独立对象树。文档就是对象字段；show --format json|md 从字段动态生成。
用 `arche show <qname> --format md --recursive --with-qname` 可以把整棵子树渲染成
一个 Markdown 文件；`--with-qname` 会在每个字段和文档段落前附加 qname，不替换
原标题。

查看帮助主题：

  arche help objects
  arche help fields
  arche help design
  arche help writing
  arche help writing-detail
  arche help kinds
  arche help naming
  arche help technical
  arche help requirement
  arche help requirement-user
  arche help requirement-story
  arche help requirement-system
  arche help requirement-module
  arche help requirement-function
  arche help concept
  arche help interaction
  arche help interaction-system
  arche help interaction-flow
  arche help interaction-<kind>     交互对象类型：顶层交互对象（page、dialog、command、
                                    mode）、容器和浮层（panel、menu、notification、
                                    tooltip）与 29 种基础对象，共 37 种
  arche help staging
  arche help source
  arche help remote
  arche help examples
