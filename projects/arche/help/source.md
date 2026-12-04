源码：

  arche source fetch
  arche source checkout <git-ref>
  arche source worktree
  arche source status
  arche source ls
  arche source cat <path>
  arche source set-url <git-url>
  arche source sync
  arche source changes
  arche source changes --base <git-ref>

Arche 不解析源码 AST。

  source fetch 在 Arche 仓库根目录初始化或 fetch 普通非裸 Git 仓库：
    根目录 .git 是 Git 元数据目录；
    源码文件直接位于根目录；
    .arche/ 写入 .gitignore 和 .git/info/exclude，不会进入源码提交。

  source sync 只维护：
    TechnicalDirectory
    TechnicalFile

  其他技术对象由使用者创建：
    technical-namespace
    technical-class / technical-struct / technical-enum /
    technical-interface / technical-mixin / technical-function
    technical-method
    technical-part

  add --file 的级联暂存规则属于暂存语义，写在 `arche help staging`，本页不重复。
