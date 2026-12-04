需求故事 RequirementStory（格式版本 4）

定义：从主角视角出发的一段完整用户旅程。故事存在的目的是满足主角的需求；
辅助用户是为了帮助主角满足需求而参与，不是故事要满足的对象。故事说明主角为什么
要做这件事、按什么顺序使用哪些功能、辅助用户如何配合、每一步看到什么结果。

主角和辅助用户按故事判定，不按用户本身固定。同一用户可以在一个故事里是主角，
在另一个故事里是辅助用户。例如：

- 在“发送快递”故事里，快递员是主角，是唯一被满足需求的人：系统帮助他更高效地
  完成工作；仓库管理员是辅助用户，他的存在是为了帮助快递员完成工作。
- 在“管理仓库货物”故事里，角色发生翻转：仓库管理员是主角，快递员是辅助用户。

故事必须涵盖满足用户需求的全部过程：从需求触发、进入系统、完成目标，到结果确认、
异常处理和恢复；不能只写一个功能或一个阶段。复杂需求可以由多个故事协同覆盖，但
每个故事必须完整覆盖它承担的那段过程。

故事中的用户都是 RequirementUser 假想角色，姓名只是代称；不得把真实人物写成
故事角色，也不得使用真实人物的姓名、身份或经历。

优先级如何影响故事设计，见 `arche help requirement`。

创建：

  arche create requirement-story --name <name> \
    --display-name <故事名称> \
    --frequency <always|often|sometimes|rarely> \
    --protagonist requirement/user/<protagonist> \
    --supporter requirement/user/<support-1> \
    --supporter requirement/user/<support-2> \
    --function requirement/system/<system>/<module>/<function> \
    --function requirement/system/<system>/<module>/<other-function>

qname 为 requirement/story/<name>，name 使用 ASCII kebab-case，例如
first-time-setup、decision-traceability。qname 中不要使用中文。

修改（只传要改的字段，参数同创建）：

  arche update requirement/story/<name> \
    --display-name <故事名称> \
    --frequency <always|often|sometimes|rarely> \
    --protagonist requirement/user/<protagonist> \
    --supporter requirement/user/<support-1> \
    --supporter requirement/user/<support-2> \
    --function requirement/system/<system>/<module>/<function> \
    --function requirement/system/<system>/<module>/<other-function>

`arche update` 只修改传入的字段，create 支持的字段参数同样适用。引用字段使用
`--protagonist`、`--supporter`、`--function`；文档字段 `preconditions`、
`narrative`、`requirement` 用 `--json` 写入。

JSON 创建和更新：

  arche create requirement-story --name <name> --json story.json
  arche update requirement/story/<name> --json story.json

  {
    "display_name": "首次初始化",
    "frequency": "often",
    "protagonist": "requirement/user/platform-admin",
    "supporters": ["requirement/user/invited-admin"],
    "functions": [
      "requirement/system/governance/initialization/create-first-admin"
    ],
    "fields": {
      "preconditions": ["平台已经部署。"],
      "narrative": {
        "type": "DocumentParagraphList",
        "items": [
          {"type": "DocumentText",
           "content": [{"type": "text", "text": "张伟使用“创建首个管理员账户”功能建立账户。"}]}
        ]
      },
      "requirement": ["满足张伟完成初始化并进入工作台的需求。"]
    }
  }

`--json` 可以传文件路径、`-`（stdin）或直接传 JSON 对象。JSON 支持当前对象的
全部字段；复杂文档字段用 `"fields"` 传入，格式同 `arche show --format json`；
JSON 最后应用，优先于普通参数。

字段顺序：

  display_name
  protagonist
  supporters
  preconditions
  frequency
  narrative
  functions
  requirement

按此顺序填写。空字段直接省略，不要写占位内容；不要调换顺序。

display_name  String
  含义：故事的用户可见名称，例如“首次初始化”“领取并执行任务”。
  写法：用一句简短、稳定的中文名称概括这段旅程；用用户能理解的名称，不用
        qname key、英文 kebab-case、技术名或“故事1”这类占位名。
  正例：首次初始化；领取并执行任务；发布与退役。
  反例：first-time-setup；RequirementStory；故事1；新故事。
  约束：name 是 qname 的本地 key；display_name 用于目录树和页面展示，必须非空，
        同一项目内保持唯一和稳定；不要与 name 互换。

protagonist  SymbolHash
  含义：本故事要满足其需求的主角。故事存在的目的就是满足主角的需求。
  写法：写单个 RequirementUser qname；主角是需求被满足的人，不是旁观者、审批人
        或运维人员；一个故事只有一个主角；主角不要写进 supporters。同一
        用户可以在另一个故事里成为辅助用户。
  正例：
    requirement/user/platform-admin
  反例：写两个主角；把主角也放进 supporters；写不在故事中的用户；
        把执行操作的运维人员当主角。
  约束：必须是 RequirementUser；主角的 needs 应能在 requirement 字段中找到对应
        条目；不能出现在 supporters 中，arche check 会校验。

supporters  Vec<SymbolHash>
  含义：为帮助主角满足需求而参与本故事的其他用户，包括配合者、被通知者和参与
        人工交接的人；他们不是故事要满足的对象。
  写法：写 RequirementUser qname 列表；只列真正与系统交互、被系统通知或参与人工
        交接、且不是主角的人；按出场顺序排列；没有辅助用户时省略。同一用户可以
        在另一个故事里成为主角。
  正例：
    requirement/user/invited-admin
    requirement/user/reviewer
  反例：把主角写进来；只列主角；漏掉配合者；列无关角色；把部门、系统或外部服务
        写进 supporters。
  约束：每个 qname 必须是 RequirementUser；不能包含 protagonist——这两条
        `arche check requirement` 会校验。另外两条是写作约定，没有校验：
        narrative 中除主角外的人都应在此列表中，辅助用户的 needs 不作为本故事的
        requirement 条目；核对时请人工比对 narrative、supporters 与 requirement 三段。

preconditions  字符串列表
  含义：故事开始前已经成立、可以核对的条件或状态。
  写法：每条写一个事实，用陈述句，写“已经……/已具备……/已配置……”；不写操作
        步骤、目的或期望；与本旅程无关的条件不要写。
  正例：部署主机已经安装平台。项目已经创建并配置源码仓库。首个管理员已经完成
        首次登录。
  反例：用户想初始化平台（这是目的，不是前置条件）。管理员点击“开始”。系统
        运行正常（无法核对）。
  约束：与 protagonist/supporters 的权限、functions 的 preconditions 一致；
        故事中不要再次完成这些条件。

frequency  频率
  含义：主角经历本故事的频繁程度，用于排序和版本安排。不是所有参与用户的平均
        频率，也不是某个辅助用户的频率。
  写法：以主角为判断对象，为故事标定一个频率等级：

        always      总是：主角每天多次或几乎每次都会经历
        often       经常：主角每天或每周经历
        sometimes   偶尔：主角每月经历
        rarely      很少：主角每季度或更低频率经历

        命令接受英文名和中文名，例如 --frequency always 或 --frequency 经常。
        没有明确频率时省略；同一项目使用同一套等级含义。
  正例：always；often；sometimes；rarely。
  反例：高；重要；经常发生；所有用户的平均频率；在“客服处理咨询”故事里，客服
        每天多次处理，客户偶尔进入该故事，却按客户的偶发参与标定频率。
  约束：只按 protagonist 的经历判断，不按 supporters；只作排序参考，不
        参与完整性校验；底层存为 u8，命令层和展示层使用名称。

narrative  DocumentParagraphList
  含义：整个故事的详细情节，按时间顺序展开的完整用户旅程，不是一句简要说明。
  写法：只放 DocumentText 普通段落，不用 topic、列表或代码块代替旅程。直接写
        情节，不单独介绍背景；从主角正在做的事写起，在情节中自然交代触发和目标。
        用户通过系统之外的方式活动或沟通时，这些活动也要写下来；只有用户与系统
        交互的动作必须写清承载的功能，并对应 functions 中的功能。线下活动不要
        伪装成功能。
        每段写一个阶段，写清用了哪个功能、谁参与、看到什么可观察结果；异常也要
        写清触发条件、结果和恢复方式。细到功能，不细到页面、按钮和字段。
  正例：
    平台管理员张伟首次初始化平台时，使用“创建首个管理员账户”功能建立账户；
    再使用“邀请管理员”功能邀请李娜；张伟打电话提醒李娜，李娜使用“接受邀请”
    功能加入后，使用“登录”功能进入工作台。邀请失败时系统返回原因，张伟修改
    邀请信息后重新邀请。
  反例：单独写一段用户背景和目标介绍；把打电话、口头沟通等线下活动硬写成功能；
        写“打开页面、点击按钮”这类没有功能承载的系统动作；只列功能清单；写
        “调用 CreateAdminService 并写入 users 表”；只写正常路径。
  约束：narrative 中的人物都在 protagonist 或 supporters 中；每个与系统
        交互的动作都对应 functions 中的功能。

  完整示例（软件开发平台）：
    罗大虎使用“创建项目”功能创建“客户回访”项目，在项目目标中写明：门店销售
    人员要能记录每次客户回访，并在约定时间收到再次联系的提醒。

    平台使用“澄清项目目标”功能询问回访对象、提醒时间、记录权限和异常处理规则；
    罗大虎在该功能中逐项回答，澄清结束后平台返回需求摘要和验收标准。

    罗大虎使用“确认需求与验收标准”功能核对摘要，发现“提醒时间由销售人员自己
    选择”没有被写进去，补充“不同客户可以使用不同提醒时间”后重新确认。后续
    开发期间平台不要求罗大虎参与技术工作；罗大虎使用“查看项目进度”功能查看已
    完成功能和待确认事项。

    平台使用“发布试用版本”功能发布试用版本；罗大虎打电话通知门店店长王芳试用；
    王芳使用“试用软件”功能录入一批真实回访记录，并从试用结果中看到默认提醒
    时间与门店习惯不符。王芳使用“提交验收反馈”功能提交问题；罗大虎使用
    “查看验收反馈”功能确认需要修改。

    平台使用“修正软件”功能处理反馈，并使用“发布新试用版本”功能再次发布。
    罗大虎使用“验收软件”功能核对新增回访、设置提醒、修改提醒时间和查看历史
    记录；王芳使用“试用软件”功能复查提醒时间。罗大虎使用“确认验收”功能通过
    验收。

    平台使用“交付软件”功能交付正式版本；罗大虎使用“查看交付结果”功能取得
    使用说明和后续问题入口。后续出现新的回访规则时，罗大虎使用“提交新需求”
    功能继续提出，不需要参与开发过程。

    示例中的功能：创建项目、澄清项目目标、确认需求与验收标准、查看项目进度、
    发布试用版本、试用软件、提交验收反馈、查看验收反馈、修正软件、发布新试用
    版本、验收软件、确认验收、交付软件、查看交付结果、提交新需求。

  完整示例（资深软件设计师）：
    资深软件设计师陈立使用“创建项目”功能创建“多渠道订单履约”项目，在项目
    目标中写明：不同销售渠道的订单统一进入履约流程，订单状态变化可追溯，库存
    扣减不能超卖。

    平台使用“澄清项目目标”功能询问渠道差异、订单状态、库存边界和异常处理
    规则；陈立在该功能中逐项回答，明确渠道适配、库存预留和状态回滚的设计约束。
    澄清结束后，陈立使用“确认需求与验收标准”功能确认需求摘要，并补充“渠道
    扩展不能修改核心履约流程”这一验收要求。

    陈立使用“编写技术设计”功能定义订单状态机、库存预留边界和渠道适配层，并
    使用“记录设计决策”功能记录“库存在订单确认时预留、在履约完成时扣减”的
    决策及备选方案。陈立使用“确认设计基线”功能确认设计后，平台使用“执行
    开发”功能开始开发。

    开发期间，陈立使用“查看项目进度”功能查看设计和开发里程碑，不介入具体
    实现。平台完成首轮开发后使用“运行测试”功能生成测试报告；陈立使用“查看
    测试报告”功能发现并发订单会出现超卖，确认库存预留边界没有覆盖并发确认
    场景。

    陈立使用“提交设计变更”功能修改库存预留规则，并再次使用“记录设计决策”
    功能记录变更原因和影响范围。设计变更提交后，陈立使用“确认设计基线”功能
    确认新的设计基线；平台使用“执行开发”功能完成修改，并再次使用“运行测试”
    功能验证，陈立使用“查看测试报告”功能确认超卖问题消失。

    陈立使用“验收软件”功能核对多渠道下单、状态追溯和库存扣减结果，使用
    “确认验收”功能通过验收；平台使用“交付软件”功能交付正式版本。

    示例中的功能：创建项目、澄清项目目标、确认需求与验收标准、编写技术设计、
    记录设计决策、确认设计基线、执行开发、查看项目进度、运行测试、查看测试
    报告、提交设计变更、验收软件、确认验收、交付软件。

  常见反例：

    1. 单独介绍背景
       反例：罗大虎经营一家小公司，没有开发经验。他一直想做客户回访系统，但
             不知道从哪里开始。后来他听说了软件开发平台，于是决定试一试。
       问题：还没有进入情节就先介绍背景；应直接从“创建项目”等动作写起，
             把必要信息融入情节。

    2. 只列功能清单
       反例：创建项目 → 澄清项目目标 → 确认需求与验收标准 → 发布试用版本
             → 验收软件 → 交付软件。
       问题：只有功能名，没有人物、动作、结果和异常；读者不知道故事如何
             推进，也不知道每一步产生了什么结果。

    3. 细到页面和按钮
       反例：罗大虎打开首页，点击“新建项目”，在名称输入框填写“客户回访”，
             点击“下一步”，在弹窗中点击“确认”。
       问题：写到页面、按钮和输入框，没有落到功能层；应写“使用‘创建项目’
             功能创建……”。

    4. 把线下活动硬写成功能
       反例：罗大虎使用“打电话”功能通知王芳试用，王芳使用“口头反馈”功能
             说不好用。
       问题：打电话、口头反馈是系统之外的沟通，不需要也不应该虚构功能；应把
             这些线下活动直接写下来，只有系统交互动作才写承载功能。

    5. 只写正常路径
       反例：罗大虎创建项目，平台澄清，罗大虎确认，平台开发，罗大虎验收，
             软件交付。
       问题：没有试用反馈、失败、修正和恢复，未覆盖满足需求的全部过程。

    6. 主角和辅助用户角色错位
       反例：王芳想完成客户回访，于是王芳创建项目、回答澄清问题、确认需求
             并验收软件，罗大虎只在最后看了一眼。
       问题：辅助用户变成了故事主角，故事目的从罗大虎的需求变成王芳的需求；
             主角和辅助用户必须按本故事要满足谁的需求判定。

    7. 写实现细节
       反例：平台调用 ClarificationService，写入 requirements 表，生成
             React 页面和 REST 接口。
       问题：这是实现细节，不是功能层叙事；应写用户通过什么功能完成了什么，
             看到了什么结果。

    8. 只写系统交互，漏掉线下过程
       反例：王芳使用“提交验收反馈”功能提交问题，平台使用“修正软件”功能修正，
             罗大虎使用“确认验收”功能通过验收。
       问题：漏掉了罗大虎通知王芳试用、王芳组织门店人员试用、两人口头核对反馈
             等线下活动；线下活动虽不对应功能，但仍要写，否则故事不完整。

functions  Vec<SymbolHash>
  含义：本故事中出现过的所有功能。
  写法：写 RequirementFunction qname 列表，覆盖 narrative 中每次有意义的系统
        动作；不包含旅程里没有出现的功能；按出现顺序排列。电话、会议、
        手工交接等线下活动不列在这里。
  正例：
    requirement/system/governance/initialization/create-first-admin
    requirement/system/governance/initialization/invite-admin
  反例：漏掉配合者使用的功能；把交互 qname 当功能；列未出现的功能凑数。
  约束：每个功能必须至少被一个故事覆盖；arche check 会校验引用类型。

requirement  字符串列表
  含义：本故事满足主角的哪些需求，以及解决主角在满足需求过程中的哪一部分问题。
  写法：每条一个主角目标，从主角视角写成“满足<主角><目标>的需求”或“解决<主角>
        在<目标>过程中<问题>的需求”；与主角的 needs 能对应；可以补充验收结果，
        但不复述操作步骤。不要写辅助用户自己的需求。
  正例：
    满足平台管理员张伟完成首次初始化并进入工作台的需求。
    满足张伟在初始化后邀请后续管理员加入、无需重复初始化的需求。
    解决张伟邀请失败后无法恢复、只能重新初始化的问题。
  反例：满足受邀管理员李娜无需再次初始化的需求（这是辅助用户的需求，不是本故事
        的目的）。调用创建账户接口。管理员点击提交按钮。
  约束：每条对应 protagonist 的 needs，而不是 supporters 的 needs；一条
        needs 通常由多个故事共同覆盖；本故事只写自己承担的部分。找不到对应条目
        时补故事或补条目。

完整示例（整段执行后 `arche check` 无输出）：

  # 每个用户都要带 priority(1..=4)、至少一条 situation 和至少一条 need
  arche create requirement-user --name platform-admin --display-name 张伟 \
    --occupation 平台管理员 --priority core \
    --situation "首次部署平台，没有可用的管理员账户" \
    --need "完成初始化并进入工作台"
  arche create requirement-user --name invited-admin --display-name 李娜 \
    --occupation 受邀管理员 --priority primary \
    --situation "收到邀请但还没有账户" \
    --need "接受邀请后立即登录"

  # RequirementSystem 的 position / app_form / users 都是必填
  arche create requirement-system --name governance --display-name "治理平台" \
    --position "面向管理员和受邀管理员的账户治理应用" \
    --app-form "网页应用" \
    --user requirement/user/platform-admin \
    --user requirement/user/invited-admin
  arche create requirement-module --name initialization \
    --parent requirement/system/governance --display-name "初始化" \
    --position "首次部署时的账户初始化"

  # type = operation 的功能必须说明 outputs 与 effects
  arche create requirement-function --name create-first-admin --parent \
    requirement/system/governance/initialization --display-name "创建首个账户" --type operation \
    --position "创建第一个管理员账户" \
    --output "创建结果与新账户编号" \
    --effect "系统中出现第一个管理员账户"
  arche create requirement-function --name invite-admin --parent \
    requirement/system/governance/initialization --display-name "邀请管理员" --type operation \
    --position "邀请其他管理员加入" \
    --output "邀请链接与邀请结果" \
    --effect "被邀请的账户进入待激活状态"

  arche create requirement-story --name first-time-setup --display-name "首次初始化"

  arche update requirement/story/first-time-setup \
    --protagonist requirement/user/platform-admin \
    --supporter requirement/user/invited-admin \
    --function requirement/system/governance/initialization/create-first-admin \
    --function requirement/system/governance/initialization/invite-admin

  # 用户的 stories 是独立字段，故事引用用户不会反向补上它
  arche update requirement/user/platform-admin --story requirement/story/first-time-setup
  arche update requirement/user/invited-admin --story requirement/story/first-time-setup

narrative 和 requirement 用 `arche update --json` 一次写入（普通段落）：

  {
    "fields": {
      "narrative": {
        "type": "DocumentParagraphList",
        "items": [
          {"type": "DocumentText",
           "content": [{"type": "text", "text": "平台管理员张伟首次部署平台后打开初始化页，填写管理员账户并提交。"}]},
          {"type": "DocumentText",
           "content": [{"type": "text", "text": "系统创建账户后让张伟登录并进入工作台；张伟随后在工作台邀请李娜，李娜接受邀请后可以登录。"}]}
        ]
      },
      "requirement": [
        "满足平台管理员张伟完成首次初始化并进入工作台的需求。",
        "满足张伟在初始化后邀请后续管理员加入、无需重复初始化的需求。"
      ]
    }
  }

  arche update requirement/story/first-time-setup --json story.json

故事必须满足 `arche help requirement` 的验证规则 3 和 8；本页只说明故事字段。

检查：

  arche show requirement/story/<name>
  arche check

  `arche check` 会验证 protagonist 和 supporters 都是 RequirementUser、
  functions 都是 RequirementFunction、protagonist 不在 supporters 中。
