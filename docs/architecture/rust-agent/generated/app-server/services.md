# App Server 进程组合

由 `serve` 以产品配置（`--product-home`）真实装配生成，只含进程层，不含 Agent 实例。重新生成：`cargo run -p xtask -- graph`。

```mermaid
%% Generated from live rutis diagnostics; do not edit.
flowchart LR
  subgraph process["process"]
    p1["root"]
    p2["rutis-loader"]
    p79["Attachments"]
    p78["goal"]
    p77["Questions"]
    p76["PromptSuggestion"]
    p75["PrepareModelHost"]
    p74["ContextCompaction"]
    p73["CommandRules"]
    p72["PromptSources"]
    p71["ShellInput"]
    p70["Recall"]
    p69["Wait"]
    p68["WorkspaceTools"]
    p67["BranchTool"]
    p66["ToolExecution"]
    p65["Permission"]
    p64["ModelProvider"]
    p63["Loop"]
    p62["Prompt"]
    p61["ContextPreparation"]
    p60["ToolRegistry"]
    p59["InputQueue"]
    p58["SessionMethods"]
    p57["TimelineTree"]
    p56["SessionBroadcast"]
    p55["session-title"]
    p54["PartRegistry"]
    p53["Transport"]
    p52["Rpc"]
    p51["Connection"]
    p50["UiHost"]
    p49["SessionHistory"]
    p48["Collaboration"]
    p47["Agents"]
    p46["CollaborationDirectory"]
    p45["AgentDirectory"]
    p44["PluginManager"]
    p43["memory"]
    p42["Environments"]
    p41["CollaborationModelPolicy"]
    p40["HooksSettings"]
    p39["PermissionRules"]
    p38["SkillsCatalog"]
    p37["ExecutionBackend"]
    p36["Scratch"]
    p35["GitWorkspace"]
    p34["output-style"]
    p33["reply-language"]
    p32["widgets"]
    p31["Terminals"]
    p30["ExecShellSettings"]
    p29["HostPlatform"]
    p28["PromptSuggestionSettings"]
    p27["ExecutionSettings"]
    p26["lsp"]
    p25["Mcp"]
    p24["McpPublication"]
    p23["AuxiliaryModelSettings"]
    p22["ModelLog"]
    p21["notifications"]
    p20["computer"]
    p19["browser"]
    p18["web"]
    p17["SettingsMethods"]
    p16["Settings"]
    p15["Modality"]
    p14["Provider"]
    p13["GrokOAuth"]
    p12["OpenAICodexOAuth"]
    p11["ManagedProviderMethods"]
    p10["PluginFiles"]
    p9["ManagedProviders"]
    p8["ManagementMethods"]
    p7["SessionStore"]
    p6["SqliteStorage"]
    p5["Aimux"]
    p4["FileStorage"]
    p3["ServerControl"]
  end
  p54 -->|"lacus_agent_runtime::parts::PartRegistry"| p79
  p54 -->|"lacus_agent_runtime::parts::PartRegistry"| p78
  p16 -->|"lacus_app_server::settings::SettingsService"| p78
  p54 -->|"lacus_agent_runtime::parts::PartRegistry"| p77
  p54 -->|"lacus_agent_runtime::parts::PartRegistry"| p76
  p54 -->|"lacus_agent_runtime::parts::PartRegistry"| p75
  p54 -->|"lacus_agent_runtime::parts::PartRegistry"| p74
  p54 -->|"lacus_agent_runtime::parts::PartRegistry"| p73
  p54 -->|"lacus_agent_runtime::parts::PartRegistry"| p72
  p54 -->|"lacus_agent_runtime::parts::PartRegistry"| p71
  p54 -->|"lacus_agent_runtime::parts::PartRegistry"| p70
  p54 -->|"lacus_agent_runtime::parts::PartRegistry"| p69
  p54 -->|"lacus_agent_runtime::parts::PartRegistry"| p68
  p54 -->|"lacus_agent_runtime::parts::PartRegistry"| p67
  p54 -->|"lacus_agent_runtime::parts::PartRegistry"| p66
  p54 -->|"lacus_agent_runtime::parts::PartRegistry"| p65
  p54 -->|"lacus_agent_runtime::parts::PartRegistry"| p64
  p54 -->|"lacus_agent_runtime::parts::PartRegistry"| p63
  p54 -->|"lacus_agent_runtime::parts::PartRegistry"| p62
  p54 -->|"lacus_agent_runtime::parts::PartRegistry"| p61
  p54 -->|"lacus_agent_runtime::parts::PartRegistry"| p60
  p54 -->|"lacus_agent_runtime::parts::PartRegistry"| p59
  p54 -->|"lacus_agent_runtime::parts::PartRegistry"| p58
  p54 -->|"lacus_agent_runtime::parts::PartRegistry"| p57
  p54 -->|"lacus_agent_runtime::parts::PartRegistry"| p56
  p54 -->|"lacus_agent_runtime::parts::PartRegistry"| p55
  p16 -->|"lacus_app_server::settings::SettingsService"| p55
  p51 -->|"lacus_app_server::connection::ConnectionHub"| p53
  p3 -->|"lacus_app_server::control::ServerControl"| p53
  p6 -->|"lacus_app_server::storage::sqlite::SqliteStorage"| p53
  p47 -->|"lacus_app_server::agents::AgentIndex"| p52
  p48 -->|"lacus_app_server::collaboration::Collaboration"| p52
  p51 -->|"lacus_app_server::connection::ConnectionHub"| p52
  p3 -->|"lacus_app_server::control::ServerControl"| p52
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p52
  p2 -->|"rutis_loader::loader::Loader"| p52
  p54 -->|"lacus_agent_runtime::parts::PartRegistry"| p51
  p3 -->|"lacus_app_server::control::ServerControl"| p51
  p50 -->|"lacus_app_server::ui_host::UiHost"| p51
  p54 -->|"lacus_agent_runtime::parts::PartRegistry"| p49
  p47 -->|"lacus_app_server::agents::AgentIndex"| p49
  p54 -->|"lacus_agent_runtime::parts::PartRegistry"| p48
  p47 -->|"lacus_app_server::agents::AgentIndex"| p48
  p46 -->|"lacus_app_server::collaboration::CollaborationDirectory"| p48
  p16 -->|"lacus_app_server::settings::SettingsService"| p48
  p54 -->|"lacus_agent_runtime::parts::PartRegistry"| p47
  p45 -->|"lacus_app_server::agents::AgentDirectory"| p47
  p16 -->|"lacus_app_server::settings::SettingsService"| p47
  p6 -->|"lacus_app_server::storage::sqlite::SqliteStorage"| p47
  p7 -->|"lacus_app_server::storage::timeline::SessionStore"| p47
  p2 -->|"rutis_loader::loader::Loader"| p47
  p54 -->|"lacus_agent_runtime::parts::PartRegistry"| p44
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p44
  p2 -->|"rutis_loader::loader::Loader"| p44
  p54 -->|"lacus_agent_runtime::parts::PartRegistry"| p43
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p43
  p16 -->|"lacus_app_server::settings::SettingsService"| p43
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p42
  p16 -->|"lacus_app_server::settings::SettingsService"| p42
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p41
  p16 -->|"lacus_app_server::settings::SettingsService"| p41
  p4 -->|"lacus_agent_capabilities::file_storage::FileStorage"| p40
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p40
  p16 -->|"lacus_app_server::settings::SettingsService"| p40
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p39
  p16 -->|"lacus_app_server::settings::SettingsService"| p39
  p29 -->|"lacus_agent_capabilities::host_platform::HostPlatform"| p38
  p54 -->|"lacus_agent_runtime::parts::PartRegistry"| p38
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p38
  p16 -->|"lacus_app_server::settings::SettingsService"| p38
  p29 -->|"lacus_agent_capabilities::host_platform::HostPlatform"| p37
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p37
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p36
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p35
  p16 -->|"lacus_app_server::settings::SettingsService"| p35
  p54 -->|"lacus_agent_runtime::parts::PartRegistry"| p34
  p16 -->|"lacus_app_server::settings::SettingsService"| p34
  p54 -->|"lacus_agent_runtime::parts::PartRegistry"| p33
  p16 -->|"lacus_app_server::settings::SettingsService"| p33
  p54 -->|"lacus_agent_runtime::parts::PartRegistry"| p32
  p29 -->|"lacus_agent_capabilities::host_platform::HostPlatform"| p31
  p54 -->|"lacus_agent_runtime::parts::PartRegistry"| p31
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p31
  p29 -->|"lacus_agent_capabilities::host_platform::HostPlatform"| p30
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p30
  p27 -->|"lacus_agent_capabilities::execution_settings::ExecutionSettingsHost"| p29
  p4 -->|"lacus_agent_capabilities::file_storage::FileStorage"| p29
  p16 -->|"lacus_app_server::settings::SettingsService"| p28
  p54 -->|"lacus_agent_runtime::parts::PartRegistry"| p27
  p16 -->|"lacus_app_server::settings::SettingsService"| p27
  p54 -->|"lacus_agent_runtime::parts::PartRegistry"| p26
  p16 -->|"lacus_app_server::settings::SettingsService"| p26
  p4 -->|"lacus_agent_capabilities::file_storage::FileStorage"| p25
  p1 -->|"lacus_agent_capabilities::host::CredentialVariablesHost"| p25
  p54 -->|"lacus_agent_runtime::parts::PartRegistry"| p25
  p24 -->|"lacus_app_server::mcp::publication::Publication"| p25
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p25
  p16 -->|"lacus_app_server::settings::SettingsService"| p25
  p1 -->|"lacus_agent_capabilities::host::CredentialVariablesHost"| p24
  p16 -->|"lacus_app_server::settings::SettingsService"| p24
  p16 -->|"lacus_app_server::settings::SettingsService"| p23
  p4 -->|"lacus_agent_capabilities::file_storage::FileStorage"| p22
  p16 -->|"lacus_app_server::settings::SettingsService"| p22
  p45 -->|"dyn rutis_bridge::session::services::HostDispatch#sessions"| p21
  p54 -->|"lacus_agent_runtime::parts::PartRegistry"| p21
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p21
  p16 -->|"lacus_app_server::settings::SettingsService"| p21
  p54 -->|"lacus_agent_runtime::parts::PartRegistry"| p20
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p20
  p16 -->|"lacus_app_server::settings::SettingsService"| p20
  p54 -->|"lacus_agent_runtime::parts::PartRegistry"| p19
  p54 -->|"lacus_agent_runtime::parts::PartRegistry"| p18
  p16 -->|"lacus_app_server::settings::SettingsService"| p18
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p17
  p16 -->|"lacus_app_server::settings::SettingsService"| p17
  p4 -->|"lacus_agent_capabilities::file_storage::FileStorage"| p16
  p6 -->|"lacus_app_server::storage::sqlite::SqliteStorage"| p16
  p14 -->|"lacus_agent_capabilities::host::ModelSelectionHost"| p15
  p14 -->|"lacus_agent_capabilities::host::SelectableModelsHost"| p15
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p15
  p16 -->|"lacus_app_server::settings::SettingsService"| p15
  p5 -->|"lacus_agent_capabilities::host::ModelHost"| p14
  p47 -->|"lacus_app_server::agents::AgentIndex"| p14
  p12 -->|"lacus_app_server::codex_oauth::OpenAICodexOAuthService"| p14
  p13 -->|"lacus_app_server::grok_oauth::GrokOAuthService"| p14
  p9 -->|"lacus_app_server::managed_provider::ManagedProviders"| p14
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p14
  p6 -->|"lacus_app_server::storage::sqlite::SqliteStorage"| p14
  p4 -->|"lacus_agent_capabilities::file_storage::FileStorage"| p13
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p13
  p4 -->|"lacus_agent_capabilities::file_storage::FileStorage"| p12
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p12
  p9 -->|"lacus_app_server::managed_provider::ManagedProviders"| p11
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p11
  p4 -->|"lacus_agent_capabilities::file_storage::FileStorage"| p10
  p6 -->|"lacus_app_server::storage::sqlite::SqliteStorage"| p7
```
