// SPDX-License-Identifier: GPL-2.0-only
/* Sony Xperia 1 V NFC-F polling transport. Loaded by the ownership service
 * only, no auto-load alias, firmware downloader or secure-element commands. */
#include <linux/delay.h>
#include <linux/gpio/consumer.h>
#include <linux/i2c.h>
#include <linux/interrupt.h>
#include <linux/module.h>
#include <linux/of.h>
#include <linux/regulator/consumer.h>
#include <net/nfc/nci_core.h>

struct pdx_nfc {
	struct completion reply;
	int answer;
	u8 expect, original;
	bool restore;
	struct i2c_client *client;
	struct nci_dev *ndev;
	struct gpio_desc *ven, *clkreq, *firm;
	struct regulator *rail;
	struct mutex bus;
	bool on;
	atomic_t fault;
	unsigned int frames, sent, reports;
};

/*
 * Poll enable is separate from RF_DISCOVER in NCI 2.0. These fixed requests
 * run between NCI transactions (after CORE_INIT or before final CORE_RESET).
 * Receive via the normal IRQ, never poll I2C or log raw packets.
 */
static int pdx_control(struct pdx_nfc *n, const u8 *p, size_t len)
{
	int ret;

	mutex_lock(&n->bus);
	if (!n->on || atomic_read(&n->fault) || n->expect) {
		mutex_unlock(&n->bus);
		return -EIO;
	}
	reinit_completion(&n->reply);
	n->answer = -ETIMEDOUT;
	n->expect = p[1];
	ret = i2c_master_send(n->client, p, len);
	if (ret != len) {
		n->expect = 0;
		mutex_unlock(&n->bus);
		return ret < 0 ? ret : -EIO;
	}
	n->sent++;
	mutex_unlock(&n->bus);
	wait_for_completion_timeout(&n->reply, msecs_to_jiffies(500));
	mutex_lock(&n->bus);
	n->expect = 0;
	ret = n->answer;
	mutex_unlock(&n->bus);
	return ret;
}

static int pdx_get_discovery(struct pdx_nfc *n)
{
	static const u8 get[] = { 0x20, 3, 2, 1, 2 };

	return pdx_control(n, get, sizeof(get));
}

static int pdx_set_discovery(struct pdx_nfc *n, u8 val)
{
	u8 set[] = { 0x20, 2, 4, 1, 2, 1, val };
	int ret;

	if (val > 3)
		return -EINVAL;
	ret = pdx_control(n, set, sizeof(set));
	if (ret)
		return ret;
	ret = pdx_get_discovery(n);
	return ret == val ? 0 : -EIO;
}

static int pdx_setup(struct nci_dev *ndev)
{
	struct pdx_nfc *n = nci_get_drvdata(ndev);
	int old, ret;

	if (ndev->nci_ver != 0x20 || ndev->manufact_id != 4)
		return -ENODEV;
	old = pdx_get_discovery(n);
	if (old < 0 || old > 3)
		return -EPROTO;
	if (!(old & 1)) {
		n->original = old;
		n->restore = true;
		ret = pdx_set_discovery(n, old | 1);
		if (ret)
			return ret;
	}
	dev_dbg(&n->client->dev, "pdx-nci poll=1 confirmed\n");
	return 0;
}

static void pdx_restore(struct pdx_nfc *n)
{
	int ret;

	if (!n->restore)
		return;
	ret = pdx_set_discovery(n, n->original);
	dev_dbg(&n->client->dev, "pdx-nci restore=%u result=%d\n", n->original, ret);
	if (!ret)
		n->restore = false;
}

static int pdx_open(struct nci_dev *ndev)
{
	struct pdx_nfc *n = nci_get_drvdata(ndev);
	int ret;

	if (n->restore)
		return -EINVAL;
	ret = regulator_enable(n->rail);

	if (ret)
		return ret;
	if (regulator_get_voltage(n->rail) != 1800000 ||
	    gpiod_get_value_cansleep(n->firm) != 0) {
		regulator_disable(n->rail);
		return -EINVAL;
	}
	atomic_set(&n->fault, 0);
	n->reports = 0;
	n->frames = 0;
	n->sent = 0;
	gpiod_set_value_cansleep(n->ven, 1);
	usleep_range(10000, 11000);
	n->on = true;
	enable_irq(n->client->irq);
	return 0;
}

static int pdx_close(struct nci_dev *ndev)
{
	struct pdx_nfc *n = nci_get_drvdata(ndev);

	if (!n->on)
		return 0;
	pdx_restore(n);
	disable_irq(n->client->irq);
	if (atomic_read(&n->fault))
		enable_irq(n->client->irq); /* balance IRQ-thread masking */
	mutex_lock(&n->bus);
	n->on = false;
	gpiod_set_value_cansleep(n->ven, 0);
	usleep_range(10000, 11000);
	regulator_disable(n->rail);
	mutex_unlock(&n->bus);
	dev_dbg(&n->client->dev, "pdx-nci off tx=%u rx=%u rf_f=%u fault=%d\n",
		 n->sent, n->frames, n->reports, atomic_read(&n->fault));
	return 0;
}

/* Only the Linux NCI initialization sequence, Type F discovery and idle.
 * No data frames, card commands, listen requests or vendor commands. */
static bool pdx_cmd(u8 *p, size_t len)
{
	if (len < 3 || len != p[2] + 3)
		return false;
	if (p[0] == 0x20 && p[1] == 0 && len == 4) {
		p[3] = NCI_RESET_TYPE_KEEP_CONFIG;
		return true;
	}
	if (p[0] == 0x20 && p[1] == 1)
		return len == 3 || (len == 5 && !p[3] && !p[4]);
	if (p[0] != 0x21)
		return false;
	switch (p[1]) {
	case 0: /* DISCOVER_MAP, generated at NCI open */
		return len >= 4 && len == 4 + p[3] * 3;
	case 3:
		return len == 6 && p[3] == 1 &&
		       p[4] == NCI_NFC_F_PASSIVE_POLL_MODE && p[5] == 1;
	case 6:
		return len == 4 && p[3] == NCI_DEACTIVATE_TYPE_IDLE_MODE;
	default:
		return false;
	}
}

static int pdx_send(struct nci_dev *ndev, struct sk_buff *skb)
{
	struct pdx_nfc *n = nci_get_drvdata(ndev);
	int ret = -EACCES;

	if (skb_ensure_writable(skb, skb->len) || !pdx_cmd(skb->data, skb->len))
		goto out;
	if (skb->data[0] == 0x20 && !skb->data[1])
		pdx_restore(n);
	mutex_lock(&n->bus);
	ret = -EIO;
	if (n->on && !atomic_read(&n->fault)) {
		ret = i2c_master_send(n->client, skb->data, skb->len);
		if (ret < 0) {
			usleep_range(10000, 11000);
			ret = i2c_master_send(n->client, skb->data, skb->len);
		}
		if (ret == skb->len) {
			n->sent++;
			ret = 0;
		} else {
			dev_warn(&n->client->dev, "pdx-nci send=%d\n", ret);
			ret = ret < 0 ? ret : -EIO;
		}
	}
	mutex_unlock(&n->bus);
out:
	kfree_skb(skb);
	return ret;
}

static irqreturn_t pdx_irq(int irq, void *data)
{
	struct pdx_nfc *n = data;
	struct sk_buff *skb = alloc_skb(NCI_MAX_PACKET_SIZE, GFP_KERNEL);
	u8 *p;
	int ret = -ENOMEM;

	mutex_lock(&n->bus);
	if (!skb || n->frames > 256)
		goto error;
	p = skb_put(skb, 3);
	ret = i2c_master_recv(n->client, p, 3);
	if (ret != 3 || p[0] == 0xff)
		goto error;
	if (p[2]) {
		ret = i2c_master_recv(n->client, skb_put(skb, p[2]), p[2]);
		if (ret != p[2])
			goto error;
	}
	n->frames++;
	if (n->expect && p[0] == 0x40 && p[1] == n->expect) {
		n->answer = -EPROTO;
		if (p[2] && !p[3]) {
			if (n->expect == 3) {
				if (p[2] == 5 && p[4] == 1 && p[5] == 2 && p[6] == 1)
					n->answer = p[7];
			} else {
				n->answer = 0;
			}
		}
		n->expect = 0;
		complete(&n->reply);
		mutex_unlock(&n->bus);
		kfree_skb(skb);
		return IRQ_HANDLED;
	}
	if (p[0] == 0x60 && !p[1] && p[2] >= 9 && p[7] >= 4)
		dev_dbg(&n->client->dev, "pdx-nci reset nci=%02x mfr=%02x info=%02x.%02x.%02x.%02x\n",
			 p[5], p[6], p[8], p[9], p[10], p[11]);
	if ((p[0] == 0x40 || p[0] == 0x41) && p[2])
		dev_dbg(&n->client->dev, "pdx-nci rsp=%02x%02x status=%02x\n", p[0], p[1], p[3]);
	if (p[0] == 0x61 && p[1] == 5 && p[2] >= 4 &&
	    p[5] == NCI_RF_PROTOCOL_T3T && p[6] == NCI_NFC_F_PASSIVE_POLL_MODE)
		n->reports++;
	mutex_unlock(&n->bus);
	nci_recv_frame(n->ndev, skb);
	return IRQ_HANDLED;
error:
	atomic_set(&n->fault, 1);
	disable_irq_nosync(irq);
	mutex_unlock(&n->bus);
	kfree_skb(skb);
	dev_warn(&n->client->dev, "pdx-nci receive stopped ret=%d\n", ret);
	return IRQ_HANDLED;
}

static const struct nci_ops pdx_ops = {
	.post_setup = pdx_setup,
	.open = pdx_open, .close = pdx_close, .send = pdx_send,
};

static int pdx_probe(struct i2c_client *c)
{
	struct device *d = &c->dev;
	struct pdx_nfc *n;
	int ret;

	if (!of_machine_is_compatible("sony,pdx234") || c->addr != 0x28 ||
	    !of_device_is_compatible(d->of_node, "sony,pdx234-sn-nci") ||
	    c->irq <= 0 || !i2c_check_functionality(c->adapter, I2C_FUNC_I2C))
		return -ENODEV;
	n = devm_kzalloc(d, sizeof(*n), GFP_KERNEL);
	if (!n)
		return -ENOMEM;
	n->client = c;
	mutex_init(&n->bus);
	init_completion(&n->reply);
	i2c_set_clientdata(c, n);
	n->rail = devm_regulator_get(d, "vdd");
	if (IS_ERR(n->rail))
		return dev_err_probe(d, PTR_ERR(n->rail), "pdx-nci vdd\n");
	n->clkreq = devm_gpiod_get(d, "clock-request", GPIOD_IN);
	if (IS_ERR(n->clkreq))
		return dev_err_probe(d, PTR_ERR(n->clkreq), "pdx-nci clkreq\n");
	n->firm = devm_gpiod_get(d, "firmware", GPIOD_OUT_LOW);
	if (IS_ERR(n->firm))
		return dev_err_probe(d, PTR_ERR(n->firm), "pdx-nci firm\n");
	n->ven = devm_gpiod_get(d, "enable", GPIOD_OUT_LOW);
	if (IS_ERR(n->ven))
		return dev_err_probe(d, PTR_ERR(n->ven), "pdx-nci ven\n");
	usleep_range(10000, 11000);
	ret = devm_request_threaded_irq(d, c->irq, NULL, pdx_irq,
				       IRQF_ONESHOT | IRQF_NO_AUTOEN, "pdx-nci", n);
	if (ret)
		return dev_err_probe(d, ret, "pdx-nci irq\n");
	n->ndev = nci_allocate_device(&pdx_ops, NFC_PROTO_FELICA_MASK, 0, 0);
	if (!n->ndev)
		return -ENOMEM;
	nci_set_drvdata(n->ndev, n);
	nci_set_parent_dev(n->ndev, d);
	ret = nci_register_device(n->ndev);
	if (ret)
		nci_free_device(n->ndev);
	else
		dev_dbg(d, "pdx-nci ready voltage=%d clkreq=%d\n",
			 regulator_get_voltage(n->rail), gpiod_get_value_cansleep(n->clkreq));
	return ret;
}

static void pdx_remove(struct i2c_client *c)
{
	struct pdx_nfc *n = i2c_get_clientdata(c);

	nci_unregister_device(n->ndev);
	nci_free_device(n->ndev);
}

static const struct of_device_id pdx_match[] = {
	{ .compatible = "sony,pdx234-sn-nci" }, {}
};

static struct i2c_driver pdx_driver = {
	.driver = { .name = "pdx234_nci", .of_match_table = pdx_match },
	.probe = pdx_probe,
	.remove = pdx_remove,
};
module_i2c_driver(pdx_driver);
MODULE_LICENSE("GPL");
MODULE_DESCRIPTION("Xperia 1 V NFC-F discovery");
