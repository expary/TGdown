-- First-run schema only. Never import into an existing installation.

CREATE TABLE `sys_role` (
  `role_id` INTEGER NOT NULL PRIMARY KEY,
  `role_name` TEXT NOT NULL,
  `role_key` TEXT NOT NULL,
  `order` INTEGER NOT NULL,
  `data_scope` TEXT NOT NULL DEFAULT '1',
  `status` TEXT NOT NULL,
  `create_dept` INTEGER,
  `remark` TEXT,
  `created_at` TEXT,
  `updated_at` TEXT,
  `deleted_at` TEXT
);

INSERT INTO `sys_role` (`role_id`, `role_name`, `role_key`, `order`, `data_scope`, `status`, `create_dept`, `remark`, `created_at`, `updated_at`, `deleted_at`) VALUES(1, '管理员', 'admin', 2, '1', '0', 103, '超级管理员', '2024-07-03 01:17:32', NULL, NULL);

CREATE TABLE `sys_user` (
  `id` INTEGER NOT NULL PRIMARY KEY,
  `dept_id` INTEGER NOT NULL,
  `role_id` INTEGER NOT NULL,
  `user_name` TEXT NOT NULL,
  `nick_name` TEXT NOT NULL,
  `user_type` TEXT DEFAULT 'sys_user',
  `email` TEXT DEFAULT '',
  `phonenumber` TEXT DEFAULT '',
  `sex` TEXT DEFAULT '0',
  `avatar` TEXT,
  `password` TEXT NOT NULL DEFAULT '',
  `status` TEXT DEFAULT '0',
  `login_ip` TEXT DEFAULT '',
  `login_date` TEXT,
  `create_dept` INTEGER,
  `create_by` INTEGER,
  `created_at` TEXT,
  `update_by` INTEGER,
  `updated_at` TEXT,
  `deleted_at` TEXT,
  `remark` TEXT
);

INSERT INTO `sys_user` (id, dept_id, role_id, user_name, nick_name, password) VALUES (1,100,1,'admin','admin','$argon2id$v=19$m=19456,t=2,p=1$M6+FVFGkM/zIAC7VZgGoLQ$zSAK9IIFN28ZsskO5s1eKKNv2g4yGw2b+CKjRa1cLvo');

CREATE TABLE `sys_login_info` (
  `info_id` INTEGER NOT NULL PRIMARY KEY,
  `uid` INTEGER NOT NULL,
  `user_name` TEXT NOT NULL DEFAULT '',
  `device_type` TEXT DEFAULT '',
  `ipaddr` TEXT DEFAULT '',
  `login_location` TEXT DEFAULT '',
  `net_work` TEXT,
  `browser` TEXT DEFAULT '',
  `os` TEXT DEFAULT '',
  `status` TEXT DEFAULT '0',
  `msg` TEXT DEFAULT '',
  `login_time` TEXT
);

CREATE INDEX `idx_sys_login_info_idx_sys_logininfor_lt` ON `sys_login_info` (`login_time`);

CREATE INDEX `idx_sys_login_info_idx_sys_logininfor_s` ON `sys_login_info` (`status`);

CREATE TABLE `sys_white_jwt` (
  `jid` INTEGER NOT NULL PRIMARY KEY,
  `uid` INTEGER NOT NULL,
  `token_id` INTEGER NOT NULL,
  `info_id` INTEGER NOT NULL,
  `token_expr` INTEGER NOT NULL,
  `created_at` TEXT NOT NULL,
  `update_at` TEXT NOT NULL,
  `deleted_at` TEXT
);

CREATE TABLE `sys_menu` (
  `id` INTEGER NOT NULL PRIMARY KEY,
  `name` TEXT,
  `title` TEXT NOT NULL,
  `i18nkey` TEXT,
  `pid` INTEGER NOT NULL DEFAULT 0,
  `order` INTEGER NOT NULL DEFAULT 0,
  `path` TEXT DEFAULT '',
  `component` TEXT,
  `redirect` TEXT,
  `href` TEXT DEFAULT '',
  `no_cache` TEXT NOT NULL DEFAULT '0',
  `menu_type` TEXT NOT NULL DEFAULT '',
  `hidden` TEXT NOT NULL DEFAULT '0',
  `active_menu` TEXT NOT NULL DEFAULT '0',
  `always_show` TEXT NOT NULL DEFAULT '0',
  `breadcrumb` TEXT NOT NULL DEFAULT '1',
  `affix` TEXT NOT NULL DEFAULT '0',
  `no_tags_view` TEXT NOT NULL DEFAULT '0',
  `can_to` TEXT NOT NULL DEFAULT '0',
  `status` TEXT NOT NULL DEFAULT '1',
  `perms` TEXT,
  `icon` TEXT DEFAULT '#',
  `created_at` TEXT,
  `updated_at` TEXT,
  `remark` TEXT DEFAULT '',
  `deleted_at` TEXT
);

INSERT INTO `sys_menu` (`id`, `name`, `title`, `i18nkey`, `pid`, `order`, `path`, `component`, `redirect`, `href`, `no_cache`, `menu_type`, `hidden`, `active_menu`, `always_show`, `breadcrumb`, `affix`, `no_tags_view`, `can_to`, `status`, `perms`, `icon`, `created_at`, `updated_at`, `remark`, `deleted_at`) VALUES(1, 'Dashboard', '首页', NULL, 0, 0, '/dashboard', '#', '/dashboard/analysis', '', '0', 'M', '0', '0', '0', '1', '0', '1', '1', '0', NULL, 'vi-ant-design:dashboard-filled', NULL, NULL, '', NULL);

INSERT INTO `sys_menu` (`id`, `name`, `title`, `i18nkey`, `pid`, `order`, `path`, `component`, `redirect`, `href`, `no_cache`, `menu_type`, `hidden`, `active_menu`, `always_show`, `breadcrumb`, `affix`, `no_tags_view`, `can_to`, `status`, `perms`, `icon`, `created_at`, `updated_at`, `remark`, `deleted_at`) VALUES(2, 'Analysis', '分析页', NULL, 1, 1, 'analysis', 'views/Dashboard/Analysis', NULL, '', '0', 'C', '0', '0', '0', '1', '0', '1', '1', '0', NULL, 'vi-ant-design:dashboard-filled', NULL, '2024-08-23 22:51:09', NULL, NULL);

INSERT INTO `sys_menu` (`id`, `name`, `title`, `i18nkey`, `pid`, `order`, `path`, `component`, `redirect`, `href`, `no_cache`, `menu_type`, `hidden`, `active_menu`, `always_show`, `breadcrumb`, `affix`, `no_tags_view`, `can_to`, `status`, `perms`, `icon`, `created_at`, `updated_at`, `remark`, `deleted_at`) VALUES(3, 'Workplace', '工作台', NULL, 1, 2, 'workplace', 'views/Dashboard/Workplace', NULL, '', '0', 'C', '0', '0', '0', '1', '0', '1', '1', '0', NULL, 'vi-ant-design:codepen-outlined', NULL, '2024-08-23 22:50:07', NULL, NULL);

CREATE TABLE `sys_role_menu` (
  `role_id` INTEGER NOT NULL,
  `menu_id` INTEGER NOT NULL,
  PRIMARY KEY (`role_id`, `menu_id`)
);

CREATE INDEX `idx_sys_role_menu_menu_id` ON `sys_role_menu` (`menu_id`);

INSERT INTO `sys_role_menu` (`role_id`, `menu_id`) VALUES(1, 1);

INSERT INTO `sys_role_menu` (`role_id`, `menu_id`) VALUES(1, 2);

INSERT INTO `sys_role_menu` (`role_id`, `menu_id`) VALUES(1, 3);

CREATE TABLE `sys_role_api` (
  `id` INTEGER NOT NULL PRIMARY KEY,
  `role_id` INTEGER NOT NULL,
  `api_id` INTEGER NOT NULL,
  `api` TEXT NOT NULL,
  `method` TEXT NOT NULL,
  `apiname` TEXT NOT NULL,
  `sort` INTEGER NOT NULL
);
