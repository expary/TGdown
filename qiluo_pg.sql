-- First-run schema only. Never import into an existing installation.

SET client_encoding = 'UTF8';
CREATE SCHEMA qiluoopen;

CREATE TABLE qiluoopen.sys_role (
    role_id bigint NOT NULL,
    role_name character varying(30) NOT NULL,
    role_key character varying(100) NOT NULL,
    "order" integer NOT NULL,
    data_scope character(1) DEFAULT '1'::bpchar NOT NULL,
    status character(1) NOT NULL,
    create_dept bigint,
    remark character varying(500),
    created_at timestamp with time zone,
    updated_at timestamp with time zone,
    deleted_at timestamp with time zone
);

ALTER TABLE ONLY qiluoopen.sys_role
    ADD CONSTRAINT idx_17009_primary PRIMARY KEY (role_id);

COPY qiluoopen.sys_role (role_id, role_name, role_key, "order", data_scope, status, create_dept, remark, created_at, updated_at, deleted_at) FROM stdin;
1	管理员	admin	2	1	0	103	超级管理员	2024-07-03 01:17:32+00	\N	\N
\.

CREATE TABLE qiluoopen.sys_user (
    id bigint NOT NULL,
    dept_id bigint NOT NULL,
    role_id bigint NOT NULL,
    user_name character varying(30) NOT NULL,
    nick_name character varying(30) NOT NULL,
    user_type character varying(10) DEFAULT 'sys_user'::character varying,
    email character varying(50) DEFAULT ''::character varying,
    phonenumber character varying(11) DEFAULT ''::character varying,
    sex character(1) DEFAULT '0'::bpchar,
    avatar character varying(256),
    password character varying(100) DEFAULT ''::character varying NOT NULL,
    status character(1) DEFAULT '0'::bpchar,
    login_ip character varying(128) DEFAULT ''::character varying,
    login_date timestamp with time zone,
    create_dept bigint,
    create_by bigint,
    created_at timestamp with time zone,
    update_by bigint,
    updated_at timestamp with time zone,
    deleted_at timestamp with time zone,
    remark character varying(500)
);

ALTER TABLE ONLY qiluoopen.sys_user
    ADD CONSTRAINT idx_17024_primary PRIMARY KEY (id);

INSERT INTO qiluoopen.sys_user (id, dept_id, role_id, user_name, nick_name, password) VALUES (1,100,1,'admin','admin','$argon2id$v=19$m=19456,t=2,p=1$M6+FVFGkM/zIAC7VZgGoLQ$zSAK9IIFN28ZsskO5s1eKKNv2g4yGw2b+CKjRa1cLvo');

CREATE TABLE qiluoopen.sys_login_info (
    info_id bigint NOT NULL,
    uid bigint NOT NULL,
    user_name character varying(50) DEFAULT ''::character varying NOT NULL,
    device_type character varying(32) DEFAULT ''::character varying,
    ipaddr character varying(128) DEFAULT ''::character varying,
    login_location character varying(255) DEFAULT ''::character varying,
    net_work character varying(255),
    browser character varying(50) DEFAULT ''::character varying,
    os character varying(50) DEFAULT ''::character varying,
    status character(1) DEFAULT '0'::bpchar,
    msg character varying(255) DEFAULT ''::character varying,
    login_time timestamp with time zone
);

ALTER TABLE ONLY qiluoopen.sys_login_info
    ADD CONSTRAINT idx_16931_primary PRIMARY KEY (info_id);

CREATE INDEX idx_16931_idx_sys_logininfor_lt ON qiluoopen.sys_login_info USING btree (login_time);

CREATE INDEX idx_16931_idx_sys_logininfor_s ON qiluoopen.sys_login_info USING btree (status);

CREATE TABLE qiluoopen.sys_white_jwt (
    jid bigint NOT NULL,
    uid bigint NOT NULL,
    token_id bigint NOT NULL,
    info_id bigint NOT NULL,
    token_expr bigint NOT NULL,
    created_at timestamp with time zone NOT NULL,
    update_at timestamp with time zone NOT NULL,
    deleted_at timestamp with time zone
);

ALTER TABLE ONLY qiluoopen.sys_white_jwt
    ADD CONSTRAINT idx_17045_primary PRIMARY KEY (jid);

CREATE TABLE qiluoopen.sys_menu (
    id bigint NOT NULL,
    name character varying(32),
    title character varying(32) NOT NULL,
    i18nkey character varying(32),
    pid bigint DEFAULT '0'::bigint NOT NULL,
    "order" integer DEFAULT 0 NOT NULL,
    path character varying(200) DEFAULT ''::character varying,
    component character varying(255),
    redirect character varying(100),
    href character varying(32) DEFAULT ''::character varying,
    no_cache character(1) DEFAULT '0'::bpchar NOT NULL,
    menu_type character(1) DEFAULT ''::bpchar NOT NULL,
    hidden character(1) DEFAULT '0'::bpchar NOT NULL,
    active_menu character(1) DEFAULT '0'::bpchar NOT NULL,
    always_show character(1) DEFAULT '0'::bpchar NOT NULL,
    breadcrumb character(1) DEFAULT '1'::bpchar NOT NULL,
    affix character(1) DEFAULT '0'::bpchar NOT NULL,
    no_tags_view character(1) DEFAULT '0'::bpchar NOT NULL,
    can_to character(1) DEFAULT '0'::bpchar NOT NULL,
    status character(1) DEFAULT '1'::bpchar NOT NULL,
    perms character varying(100),
    icon character varying(100) DEFAULT '#'::character varying,
    created_at timestamp with time zone,
    updated_at timestamp with time zone,
    remark character varying(500) DEFAULT ''::character varying,
    deleted_at timestamp with time zone
);

ALTER TABLE ONLY qiluoopen.sys_menu
    ADD CONSTRAINT idx_16960_primary PRIMARY KEY (id);

COPY qiluoopen.sys_menu (id, name, title, i18nkey, pid, "order", path, component, redirect, href, no_cache, menu_type, hidden, active_menu, always_show, breadcrumb, affix, no_tags_view, can_to, status, perms, icon, created_at, updated_at, remark, deleted_at) FROM stdin;
1	Dashboard	首页	\N	0	0	/dashboard	#	/dashboard/analysis		0	M	0	0	0	1	0	1	1	0	\N	vi-ant-design:dashboard-filled	\N	\N		\N
2	Analysis	分析页	\N	1	1	analysis	views/Dashboard/Analysis	\N		0	C	0	0	0	1	0	1	1	0	\N	vi-ant-design:dashboard-filled	\N	2024-08-23 22:51:09+00	\N	\N
3	Workplace	工作台	\N	1	2	workplace	views/Dashboard/Workplace	\N		0	C	0	0	0	1	0	1	1	0	\N	vi-ant-design:codepen-outlined	\N	2024-08-23 22:50:07+00	\N	\N
\.

CREATE TABLE qiluoopen.sys_role_menu (
    role_id bigint NOT NULL,
    menu_id bigint NOT NULL
);

ALTER TABLE ONLY qiluoopen.sys_role_menu
    ADD CONSTRAINT idx_17021_primary PRIMARY KEY (role_id, menu_id);

ALTER TABLE ONLY qiluoopen.sys_role_menu
    ADD CONSTRAINT sys_role_menu_ibfk_1 FOREIGN KEY (menu_id) REFERENCES qiluoopen.sys_menu(id) ON UPDATE RESTRICT ON DELETE RESTRICT;

ALTER TABLE ONLY qiluoopen.sys_role_menu
    ADD CONSTRAINT sys_role_menu_ibfk_2 FOREIGN KEY (role_id) REFERENCES qiluoopen.sys_role(role_id) ON UPDATE RESTRICT ON DELETE RESTRICT;

CREATE INDEX idx_17021_menu_id ON qiluoopen.sys_role_menu USING btree (menu_id);

COPY qiluoopen.sys_role_menu (role_id, menu_id) FROM stdin;
1	1
1	2
1	3
\.

CREATE TABLE qiluoopen.sys_role_api (
    id bigint NOT NULL,
    role_id bigint NOT NULL,
    api_id bigint NOT NULL,
    api character(255) NOT NULL,
    method character(10) NOT NULL,
    apiname character(32) NOT NULL,
    sort bigint NOT NULL
);

ALTER TABLE ONLY qiluoopen.sys_role_api
    ADD CONSTRAINT idx_17015_primary PRIMARY KEY (id);

CREATE INDEX idx_role_endpoint ON qiluoopen.sys_role_api (role_id, api, method);

CREATE INDEX idx_session_token_user ON qiluoopen.sys_white_jwt (token_id, uid, deleted_at);
