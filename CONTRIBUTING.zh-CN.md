[English](CONTRIBUTING.md) | [简体中文](CONTRIBUTING.zh-CN.md)

<!-- doc-id: contributing; revision: 3; status: active -->

# 贡献指南

Pixstride 在设计评审中。当前贡献范围限于文档、评审提案、仓库配置、CI 和文档工具。
查看器实现需单独获批任务后开始。

## 准备改动

阅读[写作规范](docs/STYLE_GUIDE.md)、[术语表](docs/TERMINOLOGY.md)和[构建指南](docs/zh-CN/building.md)。
添加依赖或扩展设计前先说明问题和预期结果。区分 API 约束、估算、提案和实测行为。

`main` 分支发布后，从当前 `main` 创建短命分支：

```sh
git switch main
git pull --ff-only
git switch -c docs/describe-change
```

按情况使用 `feat/*`、`fix/*`、`docs/*`、`refactor/*`、`test/*` 或 `chore/*`。
没有长期存在的 `develop` 分支。

## 文档与检查

英文和简体中文页面同步更新，在[目录](docs/document-pairs.json)中使用相同的文档 ID
和修订号。模板允许单文件包含中英文。新术语需要定义、负责人和生命周期。API 名称和
单位保持精确拼写。

```sh
python -B scripts/check_docs.py
python -B -m unittest discover -s scripts/tests
```

第二条测试文档检查器，不测试查看器。

## 提交拉取请求

用聚焦的 PR 说明问题、最终行为、证据和剩余风险。使用提供的模板。推荐 Conventional
Commits，例如 `docs: define overview page`。不要求 commit-hook 框架。

正常流程：检查通过、维护者评审、squash 合并、删除已合并的特性分支。Agent 在 push
或修改远程设置前需负责人明确授权。

不要把私人图片、生成的大文件、机器报告、本地绝对路径和凭据放进提交和 issue 附件。
