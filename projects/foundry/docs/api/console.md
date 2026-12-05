# 人类控制台（HTML）

> 认证、项目选择与错误码见 [README.md](README.md)。

## 路由

- `GET /login`、`POST /login`：登录；成功后写入会话 Cookie 并跳转到 `next`（仅允许站内路径）。
- `POST /logout`：撤销会话并清除 Cookie。
- `GET /`：工作台，汇总当前项目的议题和任务，并提供项目切换与侧边导航。
- `GET /issues`：议题收件箱，带「新建议题」入口。
- `GET /issues/new`：新建议题表单。
- `POST /issues`：表单提交（`application/x-www-form-urlencoded`）。成功返回 `303 See Other` 并跳转到新议题详情；校验失败返回 `422` 并回填表单。
- `GET /issues/{id}`：议题详情、讨论和状态转换表单。
- `POST /issues/{id}/comments`：添加评论。
- `POST /issues/{id}/transitions`：执行状态转换。
- `GET /projects`、`POST /projects`：项目列表和创建。
- `POST /projects/select`：切换当前项目 Cookie。
- `GET /projects/{id}`：项目设置与成员管理。
- `POST /projects/{id}/edit`、`POST /projects/{id}/members`、成员角色/移除表单。
- `POST /projects/{id}/delete`：删除项目及其关联数据；需要 Owner 或全局管理员。
- `GET /accounts`、`GET /accounts/{id}`、账户创建和修改（Admin）。
- `GET /workflows`：流程列表；人类账户可新建或从平台版本复制。
- `POST /workflows`、`POST /workflows/{id}/rename`、`POST /workflows/{id}/publish`：表单创建、重命名和发布。
- `GET /workflows/editor/{id}`：可视化编辑器；历史版本在 `/workflows/editor/{id}/versions/{n}`。编辑器是独立 SPA，需要部署 `web/workflow-editor/dist`。

控制台是服务端渲染，不需要 JavaScript 构建。页面按钮按项目角色隐藏或禁用；服务端仍会独立校验，不能靠隐藏按钮绕过权限。

