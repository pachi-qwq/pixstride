[English](CONTRIBUTING.md) | [简体中文](CONTRIBUTING.zh-CN.md)

<!-- doc-id: contributing; revision: 4; status: active -->

# 贡献指南

Pixstride 已有可用的查看器，大图流式读取、分块渲染和查看器界面都已合并。`Release` 工作流在有人推送
`v*` 标签时运行，打标签和发布由负责人执行。Stage D 还在计划中，未经批准不要加它的功能。文档、评审
提案、仓库配置、CI 和文档工具也欢迎贡献。

## 准备改动

先读[写作规范](docs/STYLE_GUIDE.md)、[术语表](docs/TERMINOLOGY.md)和[构建指南](docs/zh-CN/building.md)。
加依赖或扩大设计范围之前，先把问题和想要的结果写下来。写作时把 API 约束、估算、提案和实测行为分开。

从当前 `main` 创建分支：

```sh
git switch main
git pull --ff-only
git switch -c docs/describe-change
```

按情况使用 `feat/*`、`fix/*`、`docs/*`、`refactor/*`、`test/*` 或 `chore/*`。
没有长期存在的 `develop` 分支。

## 文档与检查

英文页和简体中文页一起改，改完给两个页首的修订号各加一，并同步[目录](docs/document-pairs.json)
里这一对的修订号。
每对文档共用一个文档 ID。模板可以在同一个文件里放中英文。新增术语要给出定义、负责人和生命周期。
API 名称和单位的拼写照原样保留。

```sh
python -B scripts/check_docs.py
python -B -m unittest discover -s scripts/tests
```

第二条测试文档检查器，不测试查看器。

## 提交拉取请求

一个拉取请求只做一件事，写清问题、最终落地的行为、证据和还剩哪些风险，并使用仓库提供的模板。
推荐 Conventional Commits，例如 `docs: define overview page`。不要求 commit-hook 框架。

正常流程是先跑检查，再由维护者评审，最后 squash 合并。合并后删掉那条特性分支。Agent 在 push
或改远程设置之前，需要负责人明确授权。

不要把私人图片、生成的大文件、机器报告、本地绝对路径和凭据放进提交和 issue 附件。
