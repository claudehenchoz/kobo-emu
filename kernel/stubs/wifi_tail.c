
/*
 * Kobo's scripts expect the Wi-Fi interface to appear when the driver loads,
 * so create it here instead of waiting for a netlink request. guest.c has
 * renamed the virtio link to the host to "host0".
 */
static int __init kobo_wifi_init(void)
{
	static struct { struct nlattr a; u32 v; } link __initdata = {
		{ .nla_len = NLA_HDRLEN + 4, .nla_type = IFLA_LINK } };
	struct nlattr *tb[IFLA_MAX + 1] = {};
	struct net_device *lower, *dev;
	int err = virt_wifi_init_module();

	if (err)
		return err;
	rtnl_lock();
	lower = __dev_get_by_name(&init_net, "host0");
	if (!lower) {
		err = -ENODEV;
		goto out;
	}
	link.v = lower->ifindex;
	tb[IFLA_LINK] = &link.a;
	dev = rtnl_create_link(&init_net, KOBO_IFNAME, NET_NAME_USER, &virt_wifi_link_ops, tb, NULL);
	if (IS_ERR(dev)) {
		err = PTR_ERR(dev);
		goto out;
	}
	err = virt_wifi_newlink(&init_net, dev, tb, NULL, NULL);
	if (err)
		free_netdev(dev);
out:
	rtnl_unlock();
	if (err)
		virt_wifi_cleanup_module();
	return err;
}
module_init(kobo_wifi_init);
module_exit(virt_wifi_cleanup_module);
